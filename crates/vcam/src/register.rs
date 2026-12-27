//! Регистрация в реестре. Ключи те же, что у версии 1.x.

use crate::{module, CLSID_WIFICAM, FILTER_NAME};
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::*;
use windows_core::{Error, Result, HSTRING};

/// Категория «Video Capture Sources».
const CATEGORY: &str = "{860BB310-5D01-11d0-BD3B-00A0C911CE86}";
/// MERIT_DO_NOT_USE: не перебиваем камеру по умолчанию в чужих приложениях.
const MERIT: u32 = 0x0020_0000;

fn keys() -> (String, String, String) {
    let clsid = format!("{{{CLSID_WIFICAM:?}}}");
    (format!("CLSID\\{clsid}"), format!("CLSID\\{CATEGORY}\\Instance\\{clsid}"), clsid)
}

fn set(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<()> {
    // SAFETY: обычные вызовы реестра; hkey закрывается всегда.
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CLASSES_ROOT,
            &HSTRING::from(key),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()?;
        let result = RegSetValueExW(hkey, &HSTRING::from(name), None, kind, Some(data)).ok();
        let _ = RegCloseKey(hkey);
        result
    }
}

fn set_string(key: &str, name: &str, value: &str) -> Result<()> {
    let bytes: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    set(key, name, REG_SZ, &bytes)
}

pub fn register() -> Result<()> {
    let mut path = [0u16; MAX_PATH as usize];
    // SAFETY: буфер принадлежит нам.
    let len = unsafe { GetModuleFileNameW(Some(module()), &mut path) } as usize;
    if len == 0 || len == path.len() {
        return Err(Error::from_thread());
    }
    let path = String::from_utf16_lossy(&path[..len]);
    let (class, instance, clsid) = keys();
    let server = format!("{class}\\InprocServer32");

    set_string(&class, "", FILTER_NAME)?;
    set_string(&server, "", &path)?;
    set_string(&server, "ThreadingModel", "Both")?;
    set_string(&instance, "CLSID", &clsid)?;
    set_string(&instance, "FriendlyName", FILTER_NAME)?;
    set(&instance, "Merit", REG_DWORD, &MERIT.to_le_bytes())
}

pub fn unregister() {
    let (class, instance, _) = keys();
    for key in [instance, class] {
        // SAFETY: удаляются только наши ключи; их отсутствие — не ошибка.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CLASSES_ROOT, &HSTRING::from(key));
        }
    }
}
