//! OS specific bits: single instance guard, opening files, starting with Windows.

use std::path::Path;

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use anyhow::Result;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};

    pub const AUTOSTART_SUPPORTED: bool = true;
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "ScrobbleRPC";

    pub struct SingleInstance(HANDLE);

    impl SingleInstance {
        pub fn acquire() -> Option<Self> {
            let name: Vec<u16> = "Local\\ScrobbleRPC-single-instance\0".encode_utf16().collect();
            unsafe {
                let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
                if handle.is_null() {
                    return Some(Self(handle)); // couldn't check; run anyway
                }
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    CloseHandle(handle);
                    return None;
                }
                Some(Self(handle))
            }
        }
    }

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn open_in_editor(path: &Path) {
        // .toml and .log files often have no associated program, so use Notepad.
        if let Err(e) = std::process::Command::new("notepad.exe").arg(path).spawn() {
            log::error!("Couldn't open {}: {e}", path.display());
        }
    }

    fn exe_command() -> Result<String> {
        Ok(format!("\"{}\"", std::env::current_exe()?.display()))
    }

    pub fn autostart_enabled() -> bool {
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_READ) else {
            return false;
        };
        let value: Result<String, _> = key.get_value(VALUE_NAME);
        matches!((value, exe_command()), (Ok(v), Ok(exe)) if v.eq_ignore_ascii_case(&exe))
    }

    pub fn set_autostart(enabled: bool) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE)?;
        if enabled {
            key.set_value(VALUE_NAME, &exe_command()?)?;
        } else if key.get_raw_value(VALUE_NAME).is_ok() {
            key.delete_value(VALUE_NAME)?;
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    use anyhow::{Result, bail};

    pub const AUTOSTART_SUPPORTED: bool = false;

    pub struct SingleInstance;

    impl SingleInstance {
        pub fn acquire() -> Option<Self> {
            Some(Self)
        }
    }

    pub fn open_in_editor(path: &Path) {
        if let Err(e) = open::that_detached(path) {
            log::error!("Couldn't open {}: {e}", path.display());
        }
    }

    pub fn autostart_enabled() -> bool {
        false
    }

    pub fn set_autostart(_enabled: bool) -> Result<()> {
        bail!("not supported on this platform")
    }
}

pub use imp::{AUTOSTART_SUPPORTED, SingleInstance, autostart_enabled, set_autostart};

pub fn open_in_editor(path: &Path) {
    imp::open_in_editor(path)
}
