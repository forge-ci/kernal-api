//! Windows WASAPI microphone capture over direct `windows::Win32::Media::Audio`.
//!
//! Eliminates `cpal` and `wasapi` by driving `IMMDeviceEnumerator`,
//! `IAudioClient`, and `IAudioCaptureClient` directly through the existing
//! `windows` crate dependency.

use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use tokio::sync::mpsc;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use crate::audio_capture::{to_output_chunk, AudioError, Resampler, SAMPLE_RATE};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;

fn map_win_error(err: &windows::core::Error) -> AudioError {
    if err.code() == E_ACCESSDENIED {
        AudioError::Denied
    } else if err.code().0 as u32 == 0x8007_0490 {
        // ERROR_NOT_FOUND
        AudioError::NoDevice
    } else {
        AudioError::Unavailable
    }
}

struct OpenedWasapi {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    rate: u32,
    channels: usize,
    is_float: bool,
    bits: u16,
}

fn open_wasapi() -> Result<OpenedWasapi, AudioError> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| map_win_error(&e))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(|e| map_win_error(&e))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| map_win_error(&e))?;
        let mix_ptr: *mut WAVEFORMATEX = client.GetMixFormat().map_err(|e| map_win_error(&e))?;
        if mix_ptr.is_null() {
            return Err(AudioError::Unavailable);
        }
        let fmt = *mix_ptr;
        let rate = fmt.nSamplesPerSec;
        let channels = usize::from(fmt.nChannels.max(1));
        let bits = fmt.wBitsPerSample;
        let is_float = fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            || (fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE && bits == 32);
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 500_000, 0, mix_ptr, None);
        CoTaskMemFree(Some(mix_ptr.cast()));
        init.map_err(|e| map_win_error(&e))?;
        let capture: IAudioCaptureClient = client.GetService().map_err(|e| map_win_error(&e))?;
        client.Start().map_err(|e| map_win_error(&e))?;
        Ok(OpenedWasapi {
            client,
            capture,
            rate,
            channels,
            is_float,
            bits,
        })
    }
}

fn decode_packet(
    data: *const u8,
    frames: usize,
    channels: usize,
    is_float: bool,
    bits: u16,
    silent: bool,
    scratch: &mut Vec<f32>,
) {
    let total = frames.saturating_mul(channels);
    scratch.clear();
    scratch.reserve(total);
    if silent || data.is_null() {
        scratch.resize(total, 0.0);
        return;
    }
    if is_float && bits == 32 {
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<f32>(), total) };
        scratch.extend_from_slice(slice);
    } else if bits == 16 {
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<i16>(), total) };
        scratch.extend(slice.iter().map(|&s| f32::from(s) / 32768.0));
    } else if bits == 32 && !is_float {
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<i32>(), total) };
        scratch.extend(slice.iter().map(|&s| (s as f64 / 2_147_483_648.0) as f32));
    } else {
        scratch.resize(total, 0.0);
    }
}

pub(crate) fn run_device(
    chunks: mpsc::Sender<Vec<f32>>,
    ready: std_mpsc::SyncSender<Result<u32, AudioError>>,
    stop: std_mpsc::Receiver<()>,
) {
    let _ = WAVE_FORMAT_PCM;
    let wasapi = match open_wasapi() {
        Ok(opened) => opened,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    let _ = ready.send(Ok(wasapi.rate));
    let mut resampler = Resampler::new(wasapi.rate, SAMPLE_RATE);
    let mut mono = Vec::new();
    let mut scratch = Vec::new();
    loop {
        match stop.try_recv() {
            Ok(()) | Err(std_mpsc::TryRecvError::Disconnected) => break,
            Err(std_mpsc::TryRecvError::Empty) => {}
        }
        let next = unsafe { wasapi.capture.GetNextPacketSize() }.unwrap_or(0);
        if next == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let mut data = std::ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        if unsafe {
            wasapi
                .capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
        }
        .is_ok()
        {
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT != 0;
            decode_packet(
                data,
                frames as usize,
                wasapi.channels,
                wasapi.is_float,
                wasapi.bits,
                silent,
                &mut scratch,
            );
            let _ = unsafe { wasapi.capture.ReleaseBuffer(frames) };
            let out = to_output_chunk(&scratch, wasapi.channels, &mut resampler, &mut mono);
            let _ = chunks.try_send(out);
        }
    }
    let _ = unsafe { wasapi.client.Stop() };
}
