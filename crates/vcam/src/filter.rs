//! Фильтр: состояние графа и единственный выходной пин.

use crate::enums::EnumPins;
use crate::format::fixed_name;
use crate::pin::Pin;
use crate::{Alive, Kind, PIN_NAME};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER};
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::IReferenceClock;
use windows::Win32::System::Com::IPersist_Impl;
use windows_core::{implement, ComObject, Interface, Ref, Result, GUID, PCWSTR, PWSTR};

#[implement(IBaseFilter, Agile = false)]
pub struct Filter {
    kind: Kind,
    pin: ComObject<Pin>,
    state: Mutex<State>,
    _alive: Alive,
}

struct State {
    state: FILTER_STATE,
    clock: Option<IReferenceClock>,
    /// Граф владеет фильтром, поэтому по правилам DirectShow ссылка не удерживается.
    graph: *mut c_void,
}

pub fn create(kind: Kind) -> Result<IBaseFilter> {
    let pin = ComObject::new(Pin::new(kind));
    let state = Mutex::new(State { state: State_Stopped, clock: None, graph: std::ptr::null_mut() });
    let filter: IBaseFilter = Filter { kind, pin: pin.clone(), state, _alive: Alive::new() }.into();
    pin.set_filter(&filter)?;
    Ok(filter)
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.pin.stop_streaming();
    }
}

impl Filter {
    fn set_state(&self, state: FILTER_STATE) {
        self.state.lock().unwrap().state = state;
    }
}

impl IPersist_Impl for Filter_Impl {
    fn GetClassID(&self) -> Result<GUID> {
        Ok(self.kind.clsid())
    }
}

impl IMediaFilter_Impl for Filter_Impl {
    fn Stop(&self) -> Result<()> {
        self.pin.stop_streaming();
        self.set_state(State_Stopped);
        Ok(())
    }
    /// Кадры идут уже на паузе: обычные приёмники завершают переход в неё, только
    /// получив первый кадр, и без этого граф не запустился бы.
    fn Pause(&self) -> Result<()> {
        self.pin.start_streaming();
        self.set_state(State_Paused);
        Ok(())
    }
    fn Run(&self, _start: i64) -> Result<()> {
        self.pin.start_streaming();
        self.set_state(State_Running);
        Ok(())
    }
    fn GetState(&self, _timeout: u32) -> Result<FILTER_STATE> {
        Ok(self.state.lock().unwrap().state)
    }
    fn SetSyncSource(&self, clock: Ref<IReferenceClock>) -> Result<()> {
        // прежние часы освобождаются уже без блокировки
        let _old = std::mem::replace(&mut self.state.lock().unwrap().clock, clock.cloned());
        Ok(())
    }
    fn GetSyncSource(&self) -> Result<IReferenceClock> {
        // S_OK с нулевым указателем вернуть нельзя: отсутствие часов — VFW_E_NO_CLOCK
        self.state.lock().unwrap().clock.clone().ok_or_else(|| VFW_E_NO_CLOCK.into())
    }
}

impl IBaseFilter_Impl for Filter_Impl {
    fn EnumPins(&self) -> Result<IEnumPins> {
        Ok(EnumPins::create(self.pin.to_interface(), 0))
    }
    fn FindPin(&self, id: &PCWSTR) -> Result<IPin> {
        // SAFETY: COM передаёт строку с нулём на конце; null проверен.
        let matches = !id.is_null() && unsafe { id.as_wide() }.iter().copied().eq(PIN_NAME.encode_utf16());
        if matches {
            Ok(self.pin.to_interface())
        } else {
            Err(VFW_E_NOT_FOUND.into())
        }
    }
    fn QueryFilterInfo(&self, info: *mut FILTER_INFO) -> Result<()> {
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        let graph = self.state.lock().unwrap().graph;
        // SAFETY: граф жив, пока фильтр в нём состоит; clone увеличивает счётчик.
        unsafe {
            let graph = IFilterGraph::from_raw_borrowed(&graph).cloned();
            info.write(FILTER_INFO {
                achName: fixed_name(self.kind.name()),
                pGraph: ManuallyDrop::new(graph),
            });
        }
        Ok(())
    }
    fn JoinFilterGraph(&self, graph: Ref<IFilterGraph>, _name: &PCWSTR) -> Result<()> {
        self.state.lock().unwrap().graph = graph.as_ref().map_or(std::ptr::null_mut(), |g| g.as_raw());
        Ok(())
    }
    fn QueryVendorInfo(&self) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }
}
