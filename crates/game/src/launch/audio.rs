//! The mixer belongs to the renderer PID, never to the system or desktop.
//! A session can appear late or be re-created when the audio endpoint changes.
use windows::{
    Win32::{Media::Audio::*, System::Com::*},
    core::{Interface, Result},
};

pub(crate) struct Audio;

pub(super) fn interval(active: bool) -> std::time::Duration {
    std::time::Duration::from_millis(if active { 2000 } else { 100 })
}

impl Audio {
    pub fn init() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }

    pub fn apply(&self, pid: u32, muted: bool) -> Result<bool> {
        let mut found = false;
        // The monitor holds the Child until exit. COM interfaces stay in this
        // apartment and are released before CoUninitialize.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let outputs = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for n in 0..outputs.GetCount()? {
                let Ok(device) = outputs.Item(n) else {
                    continue;
                };
                let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                    continue;
                };
                let Ok(sessions) = manager.GetSessionEnumerator() else {
                    continue;
                };
                for i in 0..sessions.GetCount()? {
                    let Ok(session) = sessions.GetSession(i) else {
                        continue;
                    };
                    let control = session.cast::<IAudioSessionControl2>()?;
                    let mut owner = 0;
                    // The generated Result<u32> also accepts the success code
                    // for shared sessions. Require S_OK and a unique owner.
                    let status = (control.vtable().GetProcessId)(control.as_raw(), &mut owner);
                    if status.0 != 0 || owner != pid {
                        continue;
                    }
                    let volume = session.cast::<ISimpleAudioVolume>()?;
                    if volume.GetMute()?.as_bool() != muted {
                        volume.SetMute(muted, std::ptr::null())?;
                    }
                    found = true;
                }
            }
        }
        Ok(found)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
