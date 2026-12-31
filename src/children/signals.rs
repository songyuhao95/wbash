use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
};

struct Subscription {
    event: OwnedHandle,
    stop: OwnedHandle,
    listener: JoinHandle<()>,
}

static EVENTS: OnceLock<Mutex<BTreeMap<i32, Subscription>>> = OnceLock::new();
static PENDING: AtomicU64 = AtomicU64::new(0);
static CHILD_COMPLETION_WAKE: AtomicBool = AtomicBool::new(false);
static ASYNC_JOB_NOTIFICATIONS: AtomicBool = AtomicBool::new(false);

fn event_name(pid: u32, signal: i32) -> Vec<u16> {
    format!(r"Local\wbash-signal-{pid}-{signal}")
        .encode_utf16()
        .chain([0])
        .collect()
}

fn coprocess_name(pid: u32) -> Vec<u16> {
    format!(r"Local\wbash-coprocess-{pid}")
        .encode_utf16()
        .chain([0])
        .collect()
}

pub struct CoprocessMarker {
    _event: OwnedHandle,
}

pub fn mark_coprocess(pid: u32) -> io::Result<CoprocessMarker> {
    let name = coprocess_name(pid);
    let handle = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(CoprocessMarker {
            _event: unsafe { OwnedHandle::from_raw_handle(handle) },
        })
    }
}

pub fn is_coprocess(pid: u32) -> bool {
    let name = coprocess_name(pid);
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if handle.is_null() {
        false
    } else {
        drop(unsafe { OwnedHandle::from_raw_handle(handle) });
        true
    }
}

pub fn subscribe_signal(signal: i32) -> io::Result<()> {
    if !(1..64).contains(&signal) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut events = EVENTS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| io::Error::other("signal event lock poisoned"))?;
    if events.contains_key(&signal) {
        return Ok(());
    }
    let name = event_name(std::process::id(), signal);
    let handle = unsafe { CreateEventW(null(), 0, 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(handle) };
    let stop_handle = unsafe { CreateEventW(null(), 1, 0, null()) };
    if stop_handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let stop = unsafe { OwnedHandle::from_raw_handle(stop_handle) };
    let listener_event = event.try_clone()?;
    let listener_stop = stop.try_clone()?;
    let listener = std::thread::Builder::new()
        .name(format!("wbash-signal-{signal}"))
        .spawn(move || {
            let handles = [
                listener_stop.as_raw_handle(),
                listener_event.as_raw_handle(),
            ];
            while unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                == WAIT_OBJECT_0 + 1
            {
                PENDING.fetch_or(1 << signal, Ordering::Release);
            }
        })?;
    events.insert(
        signal,
        Subscription {
            event,
            stop,
            listener,
        },
    );
    Ok(())
}

pub fn unsubscribe_signal(signal: i32) {
    let Some(events) = EVENTS.get() else {
        return;
    };
    let Ok(mut events) = events.lock() else {
        return;
    };
    if let Some(subscription) = events.remove(&signal) {
        unsafe { SetEvent(subscription.stop.as_raw_handle()) };
        let _ = subscription.listener.join();
        drop(subscription.event);
    }
}

pub fn send_signal(pid: u32, signal: i32) -> io::Result<bool> {
    let name = event_name(pid, signal);
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            Ok(false)
        } else {
            Err(error)
        };
    }
    let event = unsafe { OwnedHandle::from_raw_handle(handle) };
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(true)
    }
}

pub fn take_pending_signals() -> Vec<i32> {
    let pending = PENDING.swap(0, Ordering::AcqRel);
    (1..64)
        .filter(|signal| pending & (1 << signal) != 0)
        .collect()
}

#[cfg_attr(test, allow(dead_code))]
pub fn signals_pending() -> bool {
    PENDING.load(Ordering::Acquire) != 0
}

#[cfg_attr(test, allow(dead_code))]
pub fn notify_child_completion() {
    let subscribed = EVENTS
        .get()
        .and_then(|events| events.lock().ok())
        .is_some_and(|events| events.contains_key(&17));
    if subscribed || ASYNC_JOB_NOTIFICATIONS.load(Ordering::Acquire) {
        CHILD_COMPLETION_WAKE.store(true, Ordering::Release);
    }
}

pub fn set_async_job_notifications(enabled: bool) {
    ASYNC_JOB_NOTIFICATIONS.store(enabled, Ordering::Release);
}

#[cfg_attr(test, allow(dead_code))]
pub fn child_completion_pending() -> bool {
    CHILD_COMPLETION_WAKE.load(Ordering::Acquire)
}

pub fn take_child_completion_wake() -> bool {
    CHILD_COMPLETION_WAKE.swap(false, Ordering::AcqRel)
}
