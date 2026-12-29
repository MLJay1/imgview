//! Extended attributes: where Linux file managers keep tags, comments and ratings (Dolphin writes
//! `user.xdg.tags`). A file that is replaced or copied to another drive loses them otherwise.

use std::ffi::{CStr, CString};
use std::io::{Error, Result};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Calls `read` first for the size and then for the data, until both fit together.
fn read_sized(read: impl Fn(*mut u8, usize) -> isize) -> Result<Vec<u8>> {
    loop {
        let size = usize::try_from(read(std::ptr::null_mut(), 0)).map_err(|_| Error::last_os_error())?;
        let mut buf = vec![0; size];
        if size == 0 {
            return Ok(buf);
        }
        match usize::try_from(read(buf.as_mut_ptr(), size)) {
            Ok(len) => {
                buf.truncate(len);
                return Ok(buf);
            }
            // Grew in between.
            Err(_) if Error::last_os_error().raw_os_error() == Some(libc::ERANGE) => {}
            Err(_) => return Err(Error::last_os_error()),
        }
    }
}

/// Copies the `user.` attributes of `from` to `to`.
pub fn copy_user_xattrs(from: &Path, to: &Path) -> Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: the paths and names are NUL-terminated and every size is that of its buffer.
    let names = match read_sized(|buf, len| unsafe { libc::listxattr(from.as_ptr(), buf.cast(), len) }) {
        Ok(names) => names,
        Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => return Ok(()),
        Err(e) => return Err(e),
    };
    for name in names.split_inclusive(|&b| b == 0) {
        let Ok(name) = CStr::from_bytes_with_nul(name) else { continue };
        if !name.to_bytes().starts_with(b"user.") {
            continue;
        }
        let value = read_sized(|buf, len| unsafe {
            libc::getxattr(from.as_ptr(), name.as_ptr(), buf.cast(), len)
        })?;
        let set = unsafe {
            libc::setxattr(to.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
        };
        if set != 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_survive_a_copy() {
        let dir = std::env::temp_dir().join(format!("imgview_xattr_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        for file in [&a, &b, &c] {
            std::fs::write(file, b"x").unwrap();
        }
        let path = CString::new(a.as_os_str().as_bytes()).unwrap();
        let set = unsafe {
            libc::setxattr(path.as_ptr(), c"user.xdg.tags".as_ptr(), b"Owl,Fox".as_ptr().cast(), 7, 0)
        };
        // Some temp folders have no extended attributes; copying must still succeed there.
        copy_user_xattrs(&a, &b).unwrap();
        copy_user_xattrs(&c, &b).unwrap();
        if set == 0 {
            let path = CString::new(b.as_os_str().as_bytes()).unwrap();
            let value = read_sized(|buf, len| unsafe {
                libc::getxattr(path.as_ptr(), c"user.xdg.tags".as_ptr(), buf.cast(), len)
            });
            assert_eq!(value.unwrap(), b"Owl,Fox");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
