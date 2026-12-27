//! Перечислители пинов и типов данных.

use crate::format::Media;
use crate::{Alive, Kind};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows::Win32::Foundation::{E_POINTER, S_FALSE, S_OK};
use windows::Win32::Media::DirectShow::*;
use windows::Win32::Media::MediaFoundation::AM_MEDIA_TYPE;
use windows_core::{implement, Result, HRESULT};

fn finish(fetched: u32, wanted: u32, out: *mut u32) -> HRESULT {
    // SAFETY: необязательный выходной параметр COM.
    unsafe {
        if let Some(out) = out.as_mut() {
            *out = fetched;
        }
    }
    if fetched == wanted {
        S_OK
    } else {
        S_FALSE
    }
}

#[implement(IEnumPins, Agile = false)]
pub struct EnumPins {
    pin: IPin,
    pos: AtomicUsize,
    _alive: Alive,
}

impl EnumPins {
    pub fn create(pin: IPin, pos: usize) -> IEnumPins {
        Self { pin, pos: AtomicUsize::new(pos), _alive: Alive::new() }.into()
    }
}

impl IEnumPins_Impl for EnumPins_Impl {
    fn Next(&self, count: u32, out: *mut Option<IPin>, fetched: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut n = 0;
        if count > 0 && self.pos.compare_exchange(0, 1, Relaxed, Relaxed).is_ok() {
            // SAFETY: write не освобождает прежнее (неинициализированное) содержимое.
            unsafe { out.write(Some(self.pin.clone())) };
            n = 1;
        }
        finish(n, count, fetched)
    }
    fn Skip(&self, count: u32) -> Result<()> {
        self.pos.fetch_add(count as usize, Relaxed);
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.pos.store(0, Relaxed);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumPins> {
        Ok(EnumPins::create(self.pin.clone(), self.pos.load(Relaxed)))
    }
}

#[implement(IEnumMediaTypes, Agile = false)]
pub struct EnumMediaTypes {
    formats: Vec<Media>,
    pos: AtomicUsize,
    _alive: Alive,
}

impl EnumMediaTypes {
    /// Выбранный через SetFormat формат идёт первым: промежуточные фильтры
    /// пересоединяются с первым предложенным типом.
    pub fn create(kind: Kind, preferred: Media) -> IEnumMediaTypes {
        let others = Media::all(kind).into_iter().filter(|f| *f != preferred);
        Self::with(std::iter::once(preferred).chain(others).collect(), 0)
    }

    fn with(formats: Vec<Media>, pos: usize) -> IEnumMediaTypes {
        Self { formats, pos: AtomicUsize::new(pos), _alive: Alive::new() }.into()
    }
}

impl IEnumMediaTypes_Impl for EnumMediaTypes_Impl {
    fn Next(&self, count: u32, out: *mut *mut AM_MEDIA_TYPE, fetched: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut n = 0;
        while n < count {
            let Some(mt) = self.formats.get(self.pos.load(Relaxed)).and_then(|f| f.alloc_media_type().ok())
            else {
                break;
            };
            // SAFETY: вызывающий выделил место под count указателей.
            unsafe { out.add(n as usize).write(mt) };
            self.pos.fetch_add(1, Relaxed);
            n += 1;
        }
        finish(n, count, fetched)
    }
    fn Skip(&self, count: u32) -> Result<()> {
        self.pos.fetch_add(count as usize, Relaxed);
        Ok(())
    }
    fn Reset(&self) -> Result<()> {
        self.pos.store(0, Relaxed);
        Ok(())
    }
    fn Clone(&self) -> Result<IEnumMediaTypes> {
        Ok(EnumMediaTypes::with(self.formats.clone(), self.pos.load(Relaxed)))
    }
}
