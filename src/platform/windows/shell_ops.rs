use crate::core::canvas::{bake_transform_and_unpremultiply, ViewTransform};
use std::os::windows::ffi::OsStrExt;
use crate::core::folder_ops::FolderTask;
use crate::core::overview::{plan_transfer, FileOp, FileOpKind, Moves};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::Storage::FileSystem::{GetVolumePathNameW, MoveFileExW, MOVE_FILE_FLAGS};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, SHObjectProperties, SHOpenWithDialog,
    FILEOPERATION_FLAGS, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_NO_CONNECTED_ELEMENTS, FOF_RENAMEONCOLLISION, FOF_WANTNUKEWARNING,
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SHOP_FILEPATH, SIGDN_FILESYSPATH,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MessageBoxW, MsgWaitForMultipleObjects, PeekMessageW, PostQuitMessage,
    TranslateMessage, IDYES, MB_DEFBUTTON1, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MSG,
    PM_REMOVE, QS_ALLINPUT, WM_QUIT,
};
use windows::core::{implement, w, HRESULT, PCWSTR, Ref};

const CF_DIB_ID: u32 = 8;
const CF_UNICODETEXT_ID: u32 = 13;

fn clean_windows_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    crate::core::folder::strip_verbatim_prefix(&resolved)
}

/// Absolute path without the verbatim prefix, which the shell does not accept. Links are not followed:
/// the operation must act on what the user sees in the folder.
fn shell_path(path: &Path) -> OsString {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    crate::core::folder::strip_verbatim_prefix(&abs).into()
}

fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn shell_item(path: &Path) -> windows::core::Result<IShellItem> {
    let wide = to_wide(&shell_path(path));
    unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }
}

fn new_file_operation(hwnd: HWND, flags: FILEOPERATION_FLAGS) -> windows::core::Result<IFileOperation> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(flags)?;
        if !hwnd.is_invalid() {
            op.SetOwnerWindow(hwnd)?;
        }
        Ok(op)
    }
}

/// Runs a batch operation through the Windows shell, which shows its own progress window. Blocks
/// (pumping messages) until done, so it must be invoked OUTSIDE any `RefCell<WindowState>` borrow.
///
/// Nothing is ever overwritten. `moved` gets the files that were moved, also if not all of them
/// were. `on_check(done, total)` reports the checking of copies.
///
/// `Ok(false)` means the user cancelled, or some files were missing.
pub fn run_file_op(
    hwnd: HWND,
    op: &FileOp,
    sidecars: &[PathBuf],
    moved: &mut Moves,
    on_check: &mut dyn FnMut(usize, usize),
) -> Result<bool, String> {
    if let Some(job) = op.job() {
        let mut result = Ok(());
        run_while_pumping(|| result = job(), || {});
        return result.map(|()| true);
    }
    match &op.kind {
        FileOpKind::Folder(FolderTask::Copy { from, to }) => {
            let plan = [vec![(from.clone(), to.clone())]];
            let dest = to.parent().unwrap_or(to);
            return shell_transfer(hwnd, &plan, dest, true, true)
                .0
                .map_err(|e| format!("Copy failed: {}", e.message()));
        }
        FileOpKind::Folder(FolderTask::Recycle(folder)) => return recycle_folder(hwnd, folder),
        _ => {}
    }
    let files: Vec<PathBuf> = op
        .paths
        .iter()
        .chain(sidecars)
        .filter(|p| !matches!(p.try_exists(), Ok(false)))
        .cloned()
        .collect();
    if files.is_empty() {
        return Err("The files no longer exist".into());
    }
    let missing = files.len() < op.paths.len() + sidecars.len();
    let done = match &op.kind {
        FileOpKind::Recycle => recycle(hwnd, &files)?,
        FileOpKind::Rename(_) | FileOpKind::Export(_) | FileOpKind::Import(_) | FileOpKind::Folder(_) => true,
        FileOpKind::Move(dest) => transfer(hwnd, &files, dest, false, moved, on_check)?,
        FileOpKind::Copy(dest) => transfer(hwnd, &files, dest, true, moved, on_check)?,
    };
    Ok(done && !missing)
}

const RECYCLE_FLAGS: FILEOPERATION_FLAGS = FILEOPERATION_FLAGS(
    FOFX_RECYCLEONDELETE.0
        | FOF_ALLOWUNDO.0
        | FOF_NOCONFIRMATION.0
        | FOF_WANTNUKEWARNING.0
        | FOF_NO_CONNECTED_ELEMENTS.0,
);

/// Watches a delete operation and stops it before anything is deleted that would not end up in
/// the Recycle Bin. Windows itself does not even ask on network drives.
#[implement(IFileOperationProgressSink)]
struct RecycleGuard {
    refused: Rc<RefCell<Option<PathBuf>>>,
    /// Tests only want to know what would happen.
    dry_run: bool,
}

/// Recycles everything that can be recycled and returns the rest. `recycle` does it until it comes
/// to a file that would be deleted for good, and returns that one.
fn recycle_possible(
    files: &[PathBuf],
    mut recycle: impl FnMut(&[PathBuf]) -> Result<(bool, Option<PathBuf>), String>,
) -> Result<(bool, Vec<PathBuf>), String> {
    let mut refused: Vec<PathBuf> = Vec::new();
    let mut left = files.to_vec();
    loop {
        let (done, stopped_at) = recycle(&left)?;
        let Some(stopped_at) = stopped_at else { return Ok((done, refused)) };
        // Windows may spell the path in another way.
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let (key, real_path) = (path_key(&stopped_at), real(&stopped_at));
        let is_it = |p: &Path| path_key(p) == key || (real_path.is_some() && real(p) == real_path);
        // Only some files may be affected, such as those too large for the Recycle Bin. After a
        // few of them it is probably the whole folder, which would take long one by one.
        let folder = stopped_at.parent().map(path_key);
        let in_folder = |p: &PathBuf| p.parent().map(path_key) == folder;
        let whole_folder = refused.iter().filter(|p| in_folder(p)).count() >= 3;
        let (no, rest): (Vec<_>, Vec<_>) = left
            .into_iter()
            .filter(|p| p.exists())
            .partition(|p| is_it(p) || (whole_folder && in_folder(p)));
        if no.is_empty() {
            return Err("Could not move to the Recycle Bin".into());
        }
        refused.extend(no);
        left = rest;
        if left.is_empty() {
            return Ok((true, refused));
        }
    }
}

fn recycle(hwnd: HWND, files: &[PathBuf]) -> Result<bool, String> {
    let (done, left) = recycle_possible(files, |files| {
        let refused = Rc::new(RefCell::new(None));
        let result = delete_guarded(hwnd, files, &refused, false);
        match refused.take() {
            Some(file) => Ok((false, Some(file))),
            None => result
                .map(|done| (done, None))
                .map_err(|e| format!("Could not move to the Recycle Bin: {}", e.message())),
        }
    })?;
    if left.is_empty() || !done {
        return Ok(done);
    }
    let text = format!(
        "There is no Recycle Bin for this.\n\nDelete {} permanently? This cannot be undone.",
        match &left[..] {
            [one] => one.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            many => format!("{} files", many.len()),
        }
    );
    if !confirm(hwnd, &text, false) {
        return Ok(false);
    }
    let failed = left.iter().filter(|p| std::fs::remove_file(p).is_err()).count();
    if failed > 0 {
        return Err(format!("{failed} of {} files could not be deleted", left.len()));
    }
    Ok(true)
}

/// Unlike files, a folder is never deleted for good: that would be too much for one question.
fn recycle_folder(hwnd: HWND, folder: &Path) -> Result<bool, String> {
    let refused = Rc::new(RefCell::new(None));
    let result = delete_guarded(hwnd, &[folder.to_path_buf()], &refused, false);
    if refused.take().is_some() {
        return Err("This folder can't go to the Recycle Bin, so it was not deleted".into());
    }
    result.map_err(|e| format!("Could not move to the Recycle Bin: {}", e.message()))
}

fn delete_guarded(
    hwnd: HWND,
    files: &[PathBuf],
    refused: &Rc<RefCell<Option<PathBuf>>>,
    dry_run: bool,
) -> windows::core::Result<bool> {
    unsafe {
        let op = new_file_operation(hwnd, RECYCLE_FLAGS)?;
        let guard: IFileOperationProgressSink =
            RecycleGuard { refused: refused.clone(), dry_run }.into();
        for file in files {
            op.DeleteItem(&shell_item(file)?, &guard)?;
        }
        let performed = op.PerformOperations();
        if op.GetAnyOperationsAborted()?.as_bool() {
            return Ok(false);
        }
        performed.map(|()| true)
    }
}

impl IFileOperationProgressSink_Impl for RecycleGuard_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.replace(Some(shell_item_path(item.as_ref()).unwrap_or_default()));
            return Err(E_ABORT.into());
        }
        if self.dry_run { Err(E_ABORT.into()) } else { Ok(()) }
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Asks a yes/no question. Runs a message loop, like the operations above.
pub fn confirm(hwnd: HWND, text: &str, default_yes: bool) -> bool {
    let wide = to_wide(text.as_ref());
    let default = if default_yes { MB_DEFBUTTON1 } else { MB_DEFBUTTON2 };
    let style = MB_YESNO | MB_ICONWARNING | default;
    unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide.as_ptr()), w!("imgview"), style) == IDYES }
}

/// Whether both folders are certainly on the same drive, where a move only changes the name.
fn on_same_volume(a: &Path, b: &Path) -> bool {
    let volume = |dir: &Path| -> Option<Vec<u16>> {
        let real = to_wide(std::fs::canonicalize(dir).ok()?.as_os_str());
        let mut root = vec![0u16; real.len() + 2];
        unsafe { GetVolumePathNameW(PCWSTR(real.as_ptr()), &mut root) }.ok()?;
        let len = root.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&root[..len]).to_lowercase().encode_utf16().collect())
    };
    matches!((volume(a), volume(b)), (Some(a), Some(b)) if a == b)
}

fn shell_item_path(item: Option<&IShellItem>) -> Option<PathBuf> {
    let item = item?;
    unsafe {
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn path_key(path: &Path) -> String {
    shell_path(path).to_string_lossy().to_lowercase()
}

/// Records the exact destination path Windows created for each copied or moved source file.
/// Even if another program created a colliding filename mid-transfer and Windows auto-renamed
/// our copy/move, we know the exact file we produced and never touch anyone else's.
#[implement(IFileOperationProgressSink)]
struct TransferRecorder {
    moved_or_copied: Rc<RefCell<HashMap<String, PathBuf>>>,
}

impl TransferRecorder {
    fn record(&self, source: Ref<'_, IShellItem>, hr: HRESULT, created: Ref<'_, IShellItem>) {
        if hr.is_ok()
            && let (Some(src), Some(dst)) = (shell_item_path(source.as_ref()), shell_item_path(created.as_ref()))
        {
            self.moved_or_copied.borrow_mut().insert(path_key(&src), dst);
        }
    }
}

impl IFileOperationProgressSink_Impl for TransferRecorder_Impl {
    fn PostMoveItem(
        &self,
        _: u32,
        psiitem: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        hrmove: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(psiitem, hrmove, psinewlycreated);
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        psiitem: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        self.record(psiitem, hrcopy, psinewlycreated);
        Ok(())
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

fn transfer(
    hwnd: HWND,
    files: &[PathBuf],
    dest: &Path,
    copy: bool,
    moved: &mut Moves,
    on_check: &mut dyn FnMut(usize, usize),
) -> Result<bool, String> {
    let verb = if copy { "Copy" } else { "Move" };
    let plan = plan_transfer(files, dest)
        .map_err(|e| format!("{verb} failed: cannot read the target folder: {e}"))?;
    if copy {
        return shell_transfer(hwnd, &plan, dest, true, true).0
            .map_err(|e| format!("Copy failed: {}", e.message()));
    }
    // Moving between drives is copying and deleting. Windows deletes each original as soon as its
    // copy is written, although that may still be in memory only. Do it in safe order instead.
    let (near, far): (Vec<_>, Vec<_>) = plan.into_iter().partition(|group| {
        group[0].0.parent().is_some_and(|folder| on_same_volume(folder, dest))
    });
    let mut complete = true;
    if !near.is_empty() {
        let (result, created) = shell_transfer(hwnd, &near, dest, false, true);
        reunite_groups(&near, &created);
        record_moves(&near, &created, moved);
        complete &= result.map_err(|e| format!("Move failed: {}", e.message()))?;
    }
    if !far.is_empty() {
        // Without undo: undoing only this half would delete the copies.
        let (result, copied) = shell_transfer(hwnd, &far, dest, true, false);
        let (kept, total) = (AtomicUsize::new(0), far.len());
        let checked = AtomicUsize::new(0);
        run_while_pumping(
            || {
                let mut bufs = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
                for group in &far {
                    // Only remove originals when every member of the group was copied by us and
                    // verified byte-for-byte against the exact destination path Windows created.
                    let resolved: Option<Vec<(PathBuf, PathBuf)>> = group
                        .iter()
                        .map(|(src, _)| {
                            copied.get(&path_key(src)).map(|dst| (src.clone(), dst.clone()))
                        })
                        .collect();
                    let ok = resolved
                        .as_deref()
                        .is_some_and(|pairs| remove_copied_originals_with_bufs(pairs, &mut bufs).is_ok());
                    if !ok {
                        kept.fetch_add(1, Ordering::Relaxed);
                    }
                    checked.fetch_add(1, Ordering::Relaxed);
                }
            },
            || on_check(checked.load(Ordering::Relaxed), total),
        );
        record_moves(&far, &copied, moved);
        complete &= result.map_err(|e| format!("Move failed: {}", e.message()))?;
        let kept = kept.into_inner();
        if complete && kept > 0 {
            return Err(format!("{kept} of {total} originals were kept: checking the copy failed"));
        }
    }
    Ok(complete)
}

/// Adds the files that are no longer at their old place but where Windows has `created` them.
fn record_moves(
    plan: &[Vec<(PathBuf, PathBuf)>],
    created: &HashMap<String, PathBuf>,
    moved: &mut Moves,
) {
    for (source, _) in plan.iter().flatten() {
        if let Some(target) = created.get(&path_key(source))
            && matches!(source.try_exists(), Ok(false))
        {
            moved.push((source.clone(), target.clone()));
        }
    }
}

fn shell_transfer(
    hwnd: HWND,
    plan: &[Vec<(PathBuf, PathBuf)>],
    dest: &Path,
    copy: bool,
    undo: bool,
) -> (windows::core::Result<bool>, HashMap<String, PathBuf>) {
    // The planned names are free. Should one be taken meanwhile, Windows picks another instead of
    // overwriting. Without NO_CONNECTED_ELEMENTS it may move an "NAME_files" folder along.
    let mut flags = FOF_NOCONFIRMMKDIR | FOF_NO_CONNECTED_ELEMENTS | FOF_RENAMEONCOLLISION;
    if undo {
        flags |= FOF_ALLOWUNDO;
    }
    #[cfg(test)]
    {
        flags |= windows::Win32::UI::Shell::FOF_NO_UI;
    }
    let recorded = Rc::new(RefCell::new(HashMap::new()));
    // Windows reports files by their long names, but ours may be short ones (`C:\RUNNER~1\…`).
    let mut ours: HashMap<String, String> = HashMap::new();
    let res = unsafe {
        (|| -> windows::core::Result<bool> {
            let op = new_file_operation(hwnd, flags)?;
            let sink: IFileOperationProgressSink =
                TransferRecorder { moved_or_copied: Rc::clone(&recorded) }.into();
            let dest = shell_item(dest)?;
            for (source, target) in plan.iter().flatten() {
                let key = path_key(source);
                let source = shell_item(source)?;
                if let Some(long) = shell_item_path(Some(&source)) {
                    ours.insert(path_key(&long), key);
                }
                let name = to_wide(target.file_name().unwrap_or_default());
                let name = PCWSTR(name.as_ptr());
                if copy {
                    op.CopyItem(&source, &dest, name, &sink)?;
                } else {
                    op.MoveItem(&source, &dest, name, &sink)?;
                }
            }
            let performed = op.PerformOperations();
            if op.GetAnyOperationsAborted()?.as_bool() {
                return Ok(false);
            }
            performed.map(|()| true)
        })()
    };
    let recorded = recorded.take().into_iter();
    (res, recorded.map(|(key, target)| (ours.remove(&key).unwrap_or(key), target)).collect())
}

/// If only part of a picture could be moved (say its sidecar, but the RAW is in use), brings that
/// part back, so ratings and develop settings stay with their image. Only touches destinations we
/// actually created in this operation.
fn reunite_groups(plan: &[Vec<(PathBuf, PathBuf)>], moved: &HashMap<String, PathBuf>) {
    for group in plan {
        if !group.iter().any(|(source, _)| source.exists()) {
            continue;
        }
        for (source, _) in group {
            if matches!(source.try_exists(), Ok(false))
                && let Some(actual_dest) = moved.get(&path_key(source))
                && actual_dest.exists()
            {
                let (from, to) = (to_wide(actual_dest.as_os_str()), to_wide(source.as_os_str()));
                // Without flags this never replaces an existing file.
                let flags = MOVE_FILE_FLAGS(0);
                let _ = unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) };
            }
        }
    }
}

/// Second half of a move between drives: deletes the originals of one picture, but only after all
/// its copies have reached the disk and are identical.
#[cfg(test)]
fn remove_copied_originals(group: &[(PathBuf, PathBuf)]) -> std::io::Result<()> {
    let mut bufs = (vec![0u8; 256 * 1024], vec![0u8; 256 * 1024]);
    remove_copied_originals_with_bufs(group, &mut bufs)
}

fn remove_copied_originals_with_bufs(
    group: &[(PathBuf, PathBuf)],
    bufs: &mut (Vec<u8>, Vec<u8>),
) -> std::io::Result<()> {
    for (source, copy) in group {
        flush_and_compare(source, copy, bufs)?;
    }
    for (source, _) in group {
        let mut permissions = std::fs::metadata(source)?.permissions();
        let read_only = permissions.readonly();
        if read_only {
            permissions.set_readonly(false);
            std::fs::set_permissions(source, permissions.clone())?;
        }
        if let Err(e) = std::fs::remove_file(source) {
            if read_only {
                permissions.set_readonly(true);
                let _ = std::fs::set_permissions(source, permissions);
            }
            return Err(e);
        }
    }
    Ok(())
}

fn flush_and_compare(
    source: &Path,
    copy: &Path,
    (buf_a, buf_b): &mut (Vec<u8>, Vec<u8>),
) -> std::io::Result<()> {
    use std::io::Read;
    // Flushing needs write access, which a read-only copy has to be given for a moment.
    let before = std::fs::metadata(copy)?.permissions();
    if before.readonly() {
        let mut writable = before.clone();
        writable.set_readonly(false);
        std::fs::set_permissions(copy, writable)?;
    }
    let flushed =
        std::fs::OpenOptions::new().read(true).write(true).open(copy).and_then(|f| f.sync_all());
    if before.readonly() {
        std::fs::set_permissions(copy, before)?;
    }
    flushed?;

    let different = || std::io::Error::other("the copy is not identical");
    let (mut a, mut b) = (std::fs::File::open(source)?, std::fs::File::open(copy)?);
    let len = a.metadata()?.len();
    if len != b.metadata()?.len() {
        return Err(different());
    }
    let chunk = buf_a.len().min(buf_b.len()).max(1);
    let mut left = len;
    while left > 0 {
        let n = left.min(chunk as u64) as usize;
        a.read_exact(&mut buf_a[..n])?;
        b.read_exact(&mut buf_b[..n])?;
        if buf_a[..n] != buf_b[..n] {
            return Err(different());
        }
        left -= n as u64;
    }
    Ok(())
}

/// Runs `work` on another thread while the window stays responsive. Calls `tick` now and then.
fn run_while_pumping(work: impl FnOnce() + Send, mut tick: impl FnMut()) {
    let mut quit = None;
    std::thread::scope(|scope| {
        let worker = scope.spawn(work);
        let mut last_tick = std::time::Instant::now();
        while !worker.is_finished() {
            unsafe {
                MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT);
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        quit = Some(msg.wParam.0 as i32);
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if last_tick.elapsed().as_millis() >= 500 {
                last_tick = std::time::Instant::now();
                tick();
            }
        }
        // A panic must not take the app down; whatever was not checked is still there.
        let _ = worker.join();
    });
    if let Some(code) = quit {
        unsafe { PostQuitMessage(code) };
    }
}

/// Opens the native Windows File Properties dialog (Details / Metadata) for `path`.
pub fn show_file_properties(hwnd: HWND, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let clean = clean_windows_path(path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        SHObjectProperties(
            Some(hwnd),
            SHOP_FILEPATH,
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
        )
    };
    if ok.as_bool() {
        Ok(())
    } else {
        Err("Failed to open Windows File Properties".into())
    }
}

/// Opens `path` in the program that is set for this kind of file.
pub fn open_with_default_app(hwnd: HWND, path: &Path) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let file = HSTRING::from(clean_windows_path(path));
    // SAFETY: the strings are NUL-terminated and outlive the call.
    let result = unsafe { ShellExecuteW(Some(hwnd), w!("open"), &file, None, None, SW_SHOWNORMAL) };
    match result.0 as usize {
        0..=30 => Err("This video could not be opened".into()),
        31 => open_with_dialog(hwnd, path),
        _ => Ok(()),
    }
}

/// Opens the native Windows "Open with" app chooser dialog for `path`.
pub fn open_with_dialog(hwnd: HWND, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("File no longer exists on disk".into());
    }
    let clean = clean_windows_path(path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let info = OPENASINFO {
        pcszFile: PCWSTR(wide.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    match unsafe { SHOpenWithDialog(Some(hwnd), &info) } {
        Ok(()) => Ok(()),
        // HRESULT_FROM_WIN32(ERROR_CANCELLED) == 0x800704C7 — user cancelling is not an error.
        Err(err) if err.code().0 == 0x800704C7u32 as i32 => Ok(()),
        Err(err) => Err(format!("Open With dialog failed: {err}")),
    }
}

/// Reads plain UTF-16 text from the Windows clipboard (for Ctrl+V paste in the search bar).
pub fn read_text_from_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT_ID).ok()?;
            let hmem = HGLOBAL(handle.0);
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 1024 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hmem);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Copies the currently displayed upright image as a standard 32-bit bottom-up `CF_DIB`
/// to the Windows clipboard for maximum compatibility across apps.
pub fn copy_image_to_clipboard(
    hwnd: HWND,
    width: u32,
    height: u32,
    bgra: &[u8],
    has_alpha: bool,
    transform: ViewTransform,
) -> bool {
    let (out_w, out_h, pixels) =
        bake_transform_and_unpremultiply(width, height, bgra, has_alpha, transform);
    if out_w == 0 || out_h == 0 || pixels.is_empty() {
        return false;
    }

    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let row_bytes = (out_w as usize) * 4;
    let total_bytes = hdr_size + pixels.len();

    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: out_w as i32,
        biHeight: out_h as i32, // positive = bottom-up DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixels.len() as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    // Also publish a "PNG" clipboard format when transparent so modern apps preserve alpha.
    // Encoded before opening the clipboard: no other app can copy or paste while it is open.
    let png_bytes = has_alpha
        .then(|| {
            let mut rgba = pixels.clone();
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let img = image::RgbaImage::from_raw(out_w, out_h, rgba)?;
            let mut png = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .ok()?;
            Some(png)
        })
        .flatten();

    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();

        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total_bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(&hdr as *const BITMAPINFOHEADER as *const u8, ptr, hdr_size);
        let dst_pixels = ptr.add(hdr_size);
        // Write rows bottom-to-top so standard Win32 CF_DIB consumers render upright.
        for dst_y in 0..(out_h as usize) {
            let src_y = (out_h as usize) - 1 - dst_y;
            std::ptr::copy_nonoverlapping(
                pixels.as_ptr().add(src_y * row_bytes),
                dst_pixels.add(dst_y * row_bytes),
                row_bytes,
            );
        }
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_DIB_ID, Some(HANDLE(hmem.0))).is_ok();
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }

        if ok && let Some(png_bytes) = png_bytes {
            let cf_png = RegisterClipboardFormatW(w!("PNG"));
            if cf_png != 0
                && let Ok(png_hmem) = GlobalAlloc(GMEM_MOVEABLE, png_bytes.len())
            {
                let png_ptr = GlobalLock(png_hmem) as *mut u8;
                if !png_ptr.is_null() {
                    std::ptr::copy_nonoverlapping(png_bytes.as_ptr(), png_ptr, png_bytes.len());
                    let _ = GlobalUnlock(png_hmem);
                    if SetClipboardData(cf_png, Some(HANDLE(png_hmem.0))).is_err() {
                        let _ = GlobalFree(Some(png_hmem));
                    }
                } else {
                    let _ = GlobalFree(Some(HGLOBAL(png_hmem.0)));
                }
            }
        }

        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            crate::platform::windows::wic::ensure_com_initialized();
            let root =
                std::env::temp_dir().join(format!("imgview_shell_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("src")).unwrap();
            fs::create_dir_all(root.join("dst")).unwrap();
            Self(root)
        }
        fn write(&self, name: &str, content: &str) -> PathBuf {
            fs::write(self.0.join(name), content).unwrap();
            self.0.join(name)
        }
        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.join(name)).ok()
        }
        fn count(&self, dir: &str) -> usize {
            fs::read_dir(self.0.join(dir)).unwrap().count()
        }
        /// The same folder, but Windows treats it as another drive.
        fn as_network_path(&self, dir: &str) -> Option<PathBuf> {
            let p = self.0.join(dir);
            let s = p.to_str()?;
            let unc = PathBuf::from(format!(r"\\localhost\{}${}", &s[..1], &s[2..]));
            unc.is_dir().then_some(unc)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn quiet_transfer(files: &[PathBuf], dest: &Path, copy: bool) -> Result<bool, String> {
        transfer(HWND::default(), files, dest, copy, &mut Moves::new(), &mut |_, _| {})
    }

    #[test]
    fn moving_and_copying_never_overwrites() {
        let t = Folder::new("transfer");
        let files: Vec<PathBuf> =
            (0..40).map(|i| t.write(&format!("src/img ü{i}.jpg"), &format!("new{i}"))).collect();
        for i in 0..3 {
            t.write(&format!("dst/IMG Ü{i}.JPG"), "old");
        }
        let dst = t.0.join("dst");
        assert_eq!(quiet_transfer(&files[..5], &dst, true), Ok(true));
        assert_eq!((t.count("src"), t.count("dst")), (40, 8));
        let mut moved = Moves::new();
        let result = transfer(HWND::default(), &files, &dst, false, &mut moved, &mut |_, _| {});
        assert_eq!(result, Ok(true));
        assert_eq!((t.count("src"), t.count("dst")), (0, 48));
        assert_eq!(moved.len(), 40);
        assert!(moved.iter().all(|(from, to)| {
            let number = from.file_stem().unwrap().to_str().unwrap().strip_prefix("img ü").unwrap();
            fs::read_to_string(to).unwrap() == format!("new{number}")
        }));
        assert_eq!(t.read("dst/IMG Ü0.JPG").as_deref(), Some("old"));
        assert_eq!(t.read("dst/img ü0 (1).jpg").as_deref(), Some("new0"));
        assert_eq!(t.read("dst/img ü0 (2).jpg").as_deref(), Some("new0"));
        assert!(quiet_transfer(&files[..1], &t.0.join("nowhere"), false).is_err());
    }

    #[test]
    fn a_picture_moves_completely_or_not_at_all() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Folder::new("groups");
        let files =
            ["p.cr3", "p.xmp", "q.jpg"].map(|n| t.write(&format!("src/{n}"), n));
        let lock = fs::OpenOptions::new().read(true).share_mode(1).open(&files[0]).unwrap();
        assert_ne!(quiet_transfer(&files, &t.0.join("dst"), false), Ok(true));
        assert_eq!(t.read("src/p.xmp").as_deref(), Some("p.xmp"), "stays with its RAW");
        assert_eq!(t.read("src/p.cr3").as_deref(), Some("p.cr3"));
        drop(lock);
        assert_eq!(quiet_transfer(&files[..2], &t.0.join("dst"), false), Ok(true));
        assert_eq!(t.read("dst/p.xmp").as_deref(), Some("p.xmp"));

        // `reunite_groups` must NEVER move back a destination file that we did not create.
        let keep_src = t.write("src/stay.cr3", "stay");
        let missing_src = t.0.join("src/gone.xmp");
        let foreign_dst = t.write("dst/gone.xmp", "belongs to someone else");
        let plan = vec![vec![
            (keep_src, t.0.join("dst/stay.cr3")),
            (missing_src.clone(), foreign_dst.clone()),
        ]];
        reunite_groups(&plan, &HashMap::new());
        assert_eq!(t.read("dst/gone.xmp").as_deref(), Some("belongs to someone else"));
        assert!(!missing_src.exists());
    }

    #[test]
    fn moving_to_another_drive_checks_the_copies() {
        let t = Folder::new("drives");
        let Some(dst) = t.as_network_path("dst") else {
            return;
        };
        assert!(!on_same_volume(&t.0.join("src"), &dst));
        assert!(on_same_volume(&t.0.join("src"), &t.0.join("dst")));
        let files: Vec<PathBuf> =
            (0..5).map(|i| t.write(&format!("src/{i}.jpg"), &"x".repeat(i * 700_000))).collect();
        let mut p = fs::metadata(&files[1]).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&files[1], p).unwrap();
        assert_eq!(quiet_transfer(&files, &dst, false), Ok(true));
        assert_eq!((t.count("src"), t.count("dst")), (0, 5));
        let moved = fs::metadata(dst.join("1.jpg")).unwrap();
        assert!(moved.permissions().readonly() && moved.len() == 700_000);
        let mut p = moved.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        fs::set_permissions(dst.join("1.jpg"), p).unwrap();

        // Damaged, shortened or missing copies keep the original.
        let source = t.write("src/a.jpg", "good");
        for bad in [Some("goof"), Some("goo"), None] {
            match bad {
                Some(content) => drop(t.write("dst/a.jpg", content)),
                None => fs::remove_file(dst.join("a.jpg")).unwrap(),
            }
            assert!(remove_copied_originals(&[(source.clone(), dst.join("a.jpg"))]).is_err());
            assert_eq!(t.read("src/a.jpg").as_deref(), Some("good"));
        }
    }

    /// Never really deletes: the guard stops the operation right before.
    #[test]
    fn recycling_refuses_drives_without_recycle_bin() {
        let t = Folder::new("recycle");
        let file = t.write("src/a.jpg", "a");
        let refused = Rc::new(RefCell::new(None));
        for item in [file.clone(), file.parent().unwrap().to_path_buf()] {
            let _ = delete_guarded(HWND::default(), &[item], &refused, true);
            assert!(refused.borrow().is_none() && t.count("src") == 1);
        }
        if let Some(net) = t.as_network_path("src") {
            let _ = delete_guarded(HWND::default(), &[net.join("a.jpg")], &refused, true);
            // Windows may report the long spelling of a short path such as `RUNNER~1`.
            let refused = refused.take().expect("a network folder has no Recycle Bin");
            assert_eq!(fs::canonicalize(refused).unwrap(), fs::canonicalize(net.join("a.jpg")).unwrap());
            assert!(t.count("src") == 1);
            let refused = Rc::new(RefCell::new(None));
            let _ = delete_guarded(HWND::default(), &[net], &refused, true);
            assert!(refused.borrow().is_some(), "the same goes for the folder itself");
        }
    }

    #[test]
    fn a_folder_is_copied_with_everything_in_it() {
        let t = Folder::new("copy_folder");
        fs::create_dir(t.0.join("src/sub")).unwrap();
        t.write("src/sub/a.jpg", "a");
        t.write("src/notes.txt", "n");
        let (from, to) = (t.0.join("src"), t.0.join("dst").join("src"));
        let op = FolderTask::Copy { from: from.clone(), to: to.clone() }.op();
        let copied = run_file_op(HWND::default(), &op, &[], &mut Moves::new(), &mut |_, _| {});
        assert_eq!(copied, Ok(true));
        assert!(to.join("sub/a.jpg").exists() && to.join("notes.txt").exists());
        assert!(from.join("sub/a.jpg").exists());
    }

    #[test]
    fn only_files_without_a_recycle_bin_are_left_for_deletion() {
        let t = Folder::new("recycle_mixed");
        let ours: Vec<PathBuf> = (0..3).map(|i| t.write(&format!("src/{i}.jpg"), "a")).collect();
        let nas: Vec<PathBuf> = (0..9).map(|i| t.write(&format!("dst/{i}.jpg"), "a")).collect();
        let mixed = [&ours[..1], &nas, &ours[1..]].concat();
        let mut runs = 0;
        let result = recycle_possible(&mixed, |files| {
            runs += 1;
            for file in files {
                if file.starts_with(t.0.join("dst")) {
                    return Ok((false, Some(file.clone())));
                }
                fs::remove_file(file).unwrap();
            }
            Ok((true, None))
        });
        assert_eq!(result, Ok((true, nas)));
        assert_eq!((t.count("src"), t.count("dst"), runs), (0, 9, 5));
    }

    #[test]
    fn shell_paths_lose_the_verbatim_prefix() {
        assert_eq!(shell_path(Path::new(r"\\?\C:\a\b.jpg")), r"C:\a\b.jpg");
        assert_eq!(shell_path(Path::new(r"\\?\UNC\nas\p\b.jpg")), r"\\nas\p\b.jpg");
        assert_eq!(shell_path(Path::new("C:/a/b.jpg")), r"C:\a\b.jpg");
    }
}
