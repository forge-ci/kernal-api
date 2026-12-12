//! Linux ALSA microphone capture loaded dynamically from `libasound.so.2`.
//!
//! Works with PipeWire-ALSA, PulseAudio-ALSA, and raw ALSA without requiring
//! `cpal`, `alsa-sys`, or compile-time `libasound2-dev` headers.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::audio_capture::{to_output_chunk, AudioError, Resampler, SAMPLE_RATE};

const SND_PCM_STREAM_CAPTURE: c_int = 1;
const SND_PCM_NONBLOCK: c_int = 1;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;

type SndPcmOpen = unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
type SndPcmSetParams =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
type SndPcmReadi = unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong) -> c_long;
type SndPcmPrepare = unsafe extern "C" fn(*mut c_void) -> c_int;
type SndPcmClose = unsafe extern "C" fn(*mut c_void) -> c_int;

struct AlsaLib {
    handle: *mut c_void,
    pcm_open: SndPcmOpen,
    pcm_set_params: SndPcmSetParams,
    pcm_readi: SndPcmReadi,
    pcm_prepare: SndPcmPrepare,
    pcm_close: SndPcmClose,
}

impl AlsaLib {
    fn load() -> Result<Self, AudioError> {
        // SAFETY: `dlopen` / `dlsym` on standard system `libasound.so.2`.
        unsafe {
            let handle = libc::dlopen(c"libasound.so.2".as_ptr(), libc::RTLD_LAZY);
            if handle.is_null() {
                return Err(AudioError::NoDevice);
            }
            let sym = |name: &std::ffi::CStr| -> Result<*mut c_void, AudioError> {
                let ptr = libc::dlsym(handle, name.as_ptr());
                if ptr.is_null() {
                    Err(AudioError::Unavailable)
                } else {
                    Ok(ptr)
                }
            };
            let result = (|| -> Result<Self, AudioError> {
                Ok(Self {
                    handle,
                    pcm_open: std::mem::transmute::<*mut c_void, SndPcmOpen>(sym(
                        c"snd_pcm_open",
                    )?),
                    pcm_set_params: std::mem::transmute::<*mut c_void, SndPcmSetParams>(sym(
                        c"snd_pcm_set_params",
                    )?),
                    pcm_readi: std::mem::transmute::<*mut c_void, SndPcmReadi>(sym(
                        c"snd_pcm_readi",
                    )?),
                    pcm_prepare: std::mem::transmute::<*mut c_void, SndPcmPrepare>(sym(
                        c"snd_pcm_prepare",
                    )?),
                    pcm_close: std::mem::transmute::<*mut c_void, SndPcmClose>(sym(
                        c"snd_pcm_close",
                    )?),
                })
            })();
            if result.is_err() {
                libc::dlclose(handle);
            }
            result
        }
    }
}

impl Drop for AlsaLib {
    fn drop(&mut self) {
        // SAFETY: paired with `dlopen` in `load`.
        unsafe {
            libc::dlclose(self.handle);
        }
    }
}

fn map_alsa_error(rc: c_int) -> AudioError {
    let errno = rc.unsigned_abs() as i32;
    if errno == libc::EACCES || errno == libc::EPERM {
        AudioError::Denied
    } else if errno == libc::ENOENT || errno == libc::ENODEV {
        AudioError::NoDevice
    } else {
        AudioError::Unavailable
    }
}

pub(crate) fn run_device(
    chunks: mpsc::Sender<Vec<f32>>,
    ready: std_mpsc::SyncSender<Result<u32, AudioError>>,
    stop: std_mpsc::Receiver<()>,
) {
    let alsa = match AlsaLib::load() {
        Ok(lib) => lib,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    let mut pcm: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        (alsa.pcm_open)(
            &mut pcm,
            c"default".as_ptr(),
            SND_PCM_STREAM_CAPTURE,
            SND_PCM_NONBLOCK,
        )
    };
    if rc < 0 || pcm.is_null() {
        let _ = ready.send(Err(map_alsa_error(rc)));
        return;
    }

    let mut rate = SAMPLE_RATE;
    let mut params_rc = unsafe {
        (alsa.pcm_set_params)(
            pcm,
            SND_PCM_FORMAT_FLOAT_LE,
            SND_PCM_ACCESS_RW_INTERLEAVED,
            1,
            rate,
            1,
            50_000,
        )
    };
    if params_rc < 0 {
        rate = 48_000;
        params_rc = unsafe {
            (alsa.pcm_set_params)(
                pcm,
                SND_PCM_FORMAT_FLOAT_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                1,
                rate,
                1,
                50_000,
            )
        };
    }
    if params_rc < 0 {
        unsafe { (alsa.pcm_close)(pcm) };
        let _ = ready.send(Err(map_alsa_error(params_rc)));
        return;
    }

    let _ = ready.send(Ok(rate));
    let mut resampler = Resampler::new(rate, SAMPLE_RATE);
    let mut mono = Vec::new();
    let mut buf = vec![0.0_f32; 512];
    loop {
        match stop.try_recv() {
            Ok(()) | Err(std_mpsc::TryRecvError::Disconnected) => break,
            Err(std_mpsc::TryRecvError::Empty) => {}
        }
        let n = unsafe { (alsa.pcm_readi)(pcm, buf.as_mut_ptr().cast(), buf.len() as c_ulong) };
        if n > 0 {
            let samples = usize::try_from(n).unwrap_or(0).min(buf.len());
            let out = to_output_chunk(&buf[..samples], 1, &mut resampler, &mut mono);
            let _ = chunks.try_send(out);
        } else if n == -c_long::from(libc::EAGAIN) {
            std::thread::sleep(Duration::from_millis(5));
        } else if n == -c_long::from(libc::EPIPE) {
            let _ = unsafe { (alsa.pcm_prepare)(pcm) };
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    unsafe { (alsa.pcm_close)(pcm) };
}
