use std::path::{Path, PathBuf};

/// Strip Windows `\\?\` verbatim prefixes when safe for user-facing display,
/// clipboard copy, external drag payloads, and shell/tool arguments.
#[allow(dead_code)] // Wired by Wave 2b (state.rs & views).
pub fn display_path(path: &Path) -> PathBuf {
    dunce::simplified(path).to_path_buf()
}

/// On Windows release builds (`windows_subsystem = "windows"`), attach to the parent
/// process console so CLI flags like `--version` and `--help` produce visible output.
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: Attaching to the parent console is a standard Win32 call; ignoring failure
        // handles both already-attached consoles and redirected stdout/stderr pipes.
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Reveal `path` in the OS file manager (selecting the item where supported).
pub fn reveal_path_on_disk(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err("path does not exist on disk".to_string());
    }
    reveal_existing_path(path)
}

#[cfg(target_os = "windows")]
fn normalize_windows_shell_path(path: &Path) -> PathBuf {
    let resolved =
        dunce::canonicalize(path).unwrap_or_else(|_| dunce::simplified(path).to_path_buf());
    let s = resolved.to_string_lossy();
    if s.contains('/') {
        PathBuf::from(s.replace('/', "\\"))
    } else {
        resolved
    }
}

#[cfg(target_os = "windows")]
fn reveal_existing_path(path: &Path) -> Result<(), String> {
    let normalized = normalize_windows_shell_path(path);
    match reveal_windows_shell(&normalized) {
        Ok(()) => Ok(()),
        Err(shell_err) => {
            crate::logging::warn(format!(
                "SHOpenFolderAndSelectItems failed for {}: {shell_err}; falling back to parent folder open",
                normalized.display()
            ));
            let fallback_target = if normalized.is_dir() {
                normalized.as_path()
            } else {
                normalized.parent().unwrap_or(normalized.as_path())
            };
            open::that(fallback_target).map_err(|e| format!("reveal failed: {e}"))
        }
    }
}

#[cfg(target_os = "windows")]
fn reveal_windows_shell(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with a successful `CoInitializeEx` returning `S_OK`/`S_FALSE`.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct PidlGuard(*mut ITEMIDLIST);
    impl Drop for PidlGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ILCreateFromPathW`.
                unsafe {
                    ILFree(self.0.cast_const());
                }
            }
        }
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Standard COM initialization on the calling thread.
    let init_hr = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    let should_uninit = init_hr == S_OK || init_hr == S_FALSE;
    if !should_uninit && init_hr != RPC_E_CHANGED_MODE {
        return Err(format!(
            "CoInitializeEx failed (HRESULT 0x{:08x})",
            init_hr as u32
        ));
    }
    let _com = ComGuard(should_uninit);

    // SAFETY: `wide` is null-terminated UTF-16.
    let pidl = unsafe { ILCreateFromPathW(wide.as_ptr()) };
    if pidl.is_null() {
        return Err("ILCreateFromPathW returned null".to_string());
    }
    let _pidl = PidlGuard(pidl);

    // With `cidl == 0`, `SHOpenFolderAndSelectItems` opens the parent folder and
    // selects the single item identified by `pidl`, avoiding Explorer CLI quoting bugs.
    // SAFETY: `pidl` is a valid full ITEMIDLIST owned by `_pidl`.
    let hr = unsafe { SHOpenFolderAndSelectItems(pidl.cast_const(), 0, std::ptr::null(), 0) };
    if hr < 0 {
        return Err(format!(
            "SHOpenFolderAndSelectItems failed (HRESULT 0x{:08x})",
            hr as u32
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn reveal_existing_path(path: &Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("reveal failed: {e}"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn path_to_file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;

    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut uri = String::from("file://");
    for &b in canonical.as_os_str().as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            uri.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut uri, "%{b:02X}");
        }
    }
    uri
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn reveal_existing_path(path: &Path) -> Result<(), String> {
    let uri = path_to_file_uri(path);
    let mut dbus = std::process::Command::new("dbus-send");
    dbus.args([
        "--session",
        "--dest=org.freedesktop.FileManager1",
        "--type=method_call",
        "--print-reply",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1.ShowItems",
        &format!("array:string:{uri}"),
        "string:",
    ]);
    if crate::preview::run_command_with_timeout(&mut dbus, std::time::Duration::from_millis(1500))
        .is_some_and(|out| out.status.success())
    {
        return Ok(());
    }

    let fallback = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    open::that(fallback).map_err(|e| format!("reveal failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_path_simplifies_windows_verbatim_prefix() {
        #[cfg(windows)]
        {
            let verbatim = PathBuf::from(r"\\?\C:\Users\demo\file,with [chars].png");
            assert_eq!(
                display_path(&verbatim),
                PathBuf::from(r"C:\Users\demo\file,with [chars].png")
            );
        }

        let plain = PathBuf::from("relative/path/photo.png");
        assert_eq!(display_path(&plain), plain);
    }

    #[test]
    fn reveal_path_on_disk_rejects_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.png");
        let err = reveal_path_on_disk(&missing).unwrap_err();
        assert!(err.contains("does not exist"));
    }

    #[cfg(windows)]
    #[test]
    fn normalize_windows_shell_path_handles_verbatim_commas_and_quotes() {
        let dir = tempfile::tempdir().unwrap();
        let tricky = dir.path().join("a, b 'c' [0].txt");
        std::fs::write(&tricky, b"ok").unwrap();

        let verbatim = PathBuf::from(format!(r"\\?\{}", tricky.display()));
        let normalized = normalize_windows_shell_path(&verbatim);
        let text = normalized.to_string_lossy();
        assert!(
            !text.starts_with(r"\\?\"),
            "unexpected verbatim prefix: {text}"
        );
        assert!(!text.contains('/'), "unexpected forward slash: {text}");
        assert!(normalized.is_file());
    }
}
