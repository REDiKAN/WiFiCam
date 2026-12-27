//! DirectShow-источник «WiFiCam Virtual Camera» (внутрипроцессный COM-сервер, x64).
//!
//! Забирает последний кадр NV12 из разделяемой памяти, которую заполняет приложение
//! WiFiCam, и отдаёт его как веб-камеру. Второй фильтр той же DLL, «WiFiCam Virtual
//! Microphone», так же отдаёт звук с телефона. CLSID и имена совпадают с версией 1.x.
//!
//! Регистрация: `regsvr32 /s WiFiCamVirtualCam.dll` (нужны права администратора).
#![cfg(windows)]

mod enums;
mod filter;
mod format;
mod pin;
mod reader;
mod register;
#[cfg(test)]
mod tests;

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows_core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT};

/// Какой из двух фильтров создаётся.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Camera,
    Microphone,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Camera, Kind::Microphone];

    pub fn clsid(self) -> GUID {
        GUID::from_u128(match self {
            Kind::Camera => 0x8e1b7c4a_6d2f_4a93_b5c8_1f7e9d3a2b64,
            Kind::Microphone => 0xc7a1e5b2_3f4d_4b8e_9a6c_2d5e8f1b7c4a,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Camera => "WiFiCam Virtual Camera",
            Kind::Microphone => "WiFiCam Virtual Microphone",
        }
    }
}

pub const PIN_NAME: &str = "Output";

/// Живые объекты и блокировки сервера: пока их больше нуля, DLL нельзя выгружать.
static REFS: AtomicIsize = AtomicIsize::new(0);
static MODULE: AtomicIsize = AtomicIsize::new(0);

/// Учитывает объект в счётчике DLL на время своей жизни.
pub struct Alive(());

impl Alive {
    pub fn new() -> Self {
        REFS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        REFS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn module() -> HMODULE {
    HMODULE(MODULE.load(Ordering::Relaxed) as *mut c_void)
}

#[implement(IClassFactory, Agile = false)]
struct Factory {
    kind: Kind,
    _alive: Alive,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: указатели проверены; query сам увеличивает счётчик ссылок.
        unsafe {
            *out = std::ptr::null_mut();
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            filter::create(self.kind)?.query(iid, out).ok()
        }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        REFS.fetch_add(if lock.as_bool() { 1 } else { -1 }, Ordering::SeqCst);
        Ok(())
    }
}

/// # Safety
/// Вызывается COM с корректными указателями.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || clsid.is_null() || iid.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    let Some(kind) = Kind::ALL.into_iter().find(|k| k.clsid() == *clsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    IClassFactory::from(Factory { kind, _alive: Alive::new() }).query(iid, out)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if REFS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    register::register().into()
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    register::unregister();
    S_OK
}

#[no_mangle]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> BOOL {
    const DLL_PROCESS_ATTACH: u32 = 1;
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0 as isize, Ordering::Relaxed);
    }
    true.into()
}
