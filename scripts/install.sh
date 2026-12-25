#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_or_pkg_root="$(cd "${script_dir}/.." && pwd)"

if [[ -f "${repo_or_pkg_root}/imgview" ]]; then
    src_bin="${repo_or_pkg_root}/imgview"
elif [[ -f "${repo_or_pkg_root}/target/release/imgview" ]]; then
    src_bin="${repo_or_pkg_root}/target/release/imgview"
else
    echo "imgview binary not found. Run 'cargo build --release' first or extract the release tarball." >&2
    exit 1
fi

install_dir="${HOME}/.local/bin"
dst_bin="${install_dir}/imgview"
config_dir="${XDG_CONFIG_HOME:-${HOME}/.config}/imgview"
config_path="${config_dir}/config.json"
backup_path="${config_dir}/config.json.bak"

had_config=0
if [[ -f "${config_path}" ]]; then
    had_config=1
    mkdir -p "${config_dir}"
    cp -f "${config_path}" "${backup_path}"
fi

mkdir -p "${install_dir}"
tmp_bin="${dst_bin}.tmp.$$"
install -m 0755 "${src_bin}" "${tmp_bin}"
mv -f "${tmp_bin}" "${dst_bin}"
echo "Installed imgview to: ${dst_bin}"

echo "Registering desktop entry & MIME associations (per-user, no sudo required)..."
if ! "${dst_bin}" --register; then
    echo "Warning: imgview --register exited with non-zero status." >&2
fi

if [[ "${had_config}" -eq 1 ]]; then
    if ! "${dst_bin}" --migrate-config || [[ ! -s "${config_path}" ]]; then
        cp -f "${backup_path}" "${config_path}"
        echo "Config migration failed; restored original settings from ${backup_path}" >&2
        exit 1
    fi
    echo "Preserved and migrated settings at: ${config_path} (backup: ${backup_path})"
else
    echo "No existing settings found at ${config_path} (defaults will be created on first launch)."
fi

case ":${PATH}:" in
    *":${install_dir}:"*|*":${install_dir}/:"*) ;;
    *) echo "Note: add ${install_dir} to your PATH to launch 'imgview' from a terminal." ;;
esac

echo "Done! You can now open images with imgview or set it as default in your desktop settings."
