//! macOS CoreAudio AudioQueue microphone capture via `AudioToolbox.framework`.
//!
//! Eliminates `cpal`, `coreaudio-rs`, and `coreaudio-sys` by calling Apple's
//! stable `AudioQueueNewInput` C ABI directly.

use std::ffi::c_void;
use std::sync::mpsc as std_mpsc;

use tokio::sync::mpsc;

use crate::audio_capture::{to_output_chunk, AudioError, Resampler, SAMPLE_RATE};

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_LINEAR_PCM_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const BUFFER_COUNT: usize = 3;
const FRAMES_PER_BUFFER: u32 = 512;

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    audio_data_bytes_capacity: u32,
    audio_data: *mut c_void,
    audio_data_byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type AudioQueueRef = *mut c_void;
type AudioQueueInputCallback = unsafe extern "C" fn(
    user_data: *mut c_void,
    queue: AudioQueueRef,
    buffer: *mut AudioQueueBuffer,
    start_time: *const c_void,
    num_packets: u32,
    packet_desc: *const c_void,
);

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewInput(
        format: *const AudioStreamBasicDescription,
        callback: AudioQueueInputCallback,
        user_data: *mut c_void,
        callback_run_loop: *const c_void,
        callback_run_loop_mode: *const c_void,
        flags: u32,
        out_queue: *mut AudioQueueRef,
    ) -> i32;
    fn AudioQueueAllocateBuffer(
        queue: AudioQueueRef,
        buffer_byte_size: u32,
        out_buffer: *mut *mut AudioQueueBuffer,
    ) -> i32;
    fn AudioQueueEnqueueBuffer(
        queue: AudioQueueRef,
        buffer: *mut AudioQueueBuffer,
        num_packet_descs: u32,
        packet_descs: *const c_void,
    ) -> i32;
    fn AudioQueueStart(queue: AudioQueueRef, start_time: *const c_void) -> i32;
    fn AudioQueueStop(queue: AudioQueueRef, immediate: u8) -> i32;
    fn AudioQueueDispose(queue: AudioQueueRef, immediate: u8) -> i32;
}

struct CallbackState {
    chunks: mpsc::Sender<Vec<f32>>,
    resampler: Resampler,
    mono: Vec<f32>,
}

unsafe extern "C" fn input_callback(
    user_data: *mut c_void,
    queue: AudioQueueRef,
    buffer: *mut AudioQueueBuffer,
    _start_time: *const c_void,
    _num_packets: u32,
    _packet_desc: *const c_void,
) {
    if user_data.is_null() || buffer.is_null() {
        return;
    }
    let state = unsafe { &mut *user_data.cast::<CallbackState>() };
    let buf = unsafe { &*buffer };
    let sample_count = (buf.audio_data_byte_size as usize) / std::mem::size_of::<f32>();
    if sample_count > 0 && !buf.audio_data.is_null() {
        let data =
            unsafe { std::slice::from_raw_parts(buf.audio_data.cast::<f32>(), sample_count) };
        let out = to_output_chunk(data, 1, &mut state.resampler, &mut state.mono);
        let _ = state.chunks.try_send(out);
    }
    let _ = unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()) };
}

pub(crate) fn run_device(
    chunks: mpsc::Sender<Vec<f32>>,
    ready: std_mpsc::SyncSender<Result<u32, AudioError>>,
    stop: std_mpsc::Receiver<()>,
) {
    let format = AudioStreamBasicDescription {
        sample_rate: f64::from(SAMPLE_RATE),
        format_id: K_AUDIO_FORMAT_LINEAR_PCM,
        format_flags: K_LINEAR_PCM_FORMAT_FLAG_IS_FLOAT | K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED,
        bytes_per_packet: 4,
        frames_per_packet: 1,
        bytes_per_frame: 4,
        channels_per_frame: 1,
        bits_per_channel: 32,
        reserved: 0,
    };
    let mut state = Box::new(CallbackState {
        chunks,
        resampler: Resampler::new(SAMPLE_RATE, SAMPLE_RATE),
        mono: Vec::new(),
    });
    let mut queue: AudioQueueRef = std::ptr::null_mut();
    let status = unsafe {
        AudioQueueNewInput(
            &format,
            input_callback,
            (&mut *state as *mut CallbackState).cast(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut queue,
        )
    };
    if status != 0 || queue.is_null() {
        let _ = ready.send(Err(AudioError::NoDevice));
        return;
    }
    let byte_size = FRAMES_PER_BUFFER * 4;
    for _ in 0..BUFFER_COUNT {
        let mut buffer: *mut AudioQueueBuffer = std::ptr::null_mut();
        if unsafe { AudioQueueAllocateBuffer(queue, byte_size, &mut buffer) } != 0
            || buffer.is_null()
            || unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()) } != 0
        {
            unsafe {
                let _ = AudioQueueDispose(queue, 1);
            }
            let _ = ready.send(Err(AudioError::Unavailable));
            return;
        }
    }
    if unsafe { AudioQueueStart(queue, std::ptr::null()) } != 0 {
        unsafe {
            let _ = AudioQueueDispose(queue, 1);
        }
        let _ = ready.send(Err(AudioError::Unavailable));
        return;
    }
    let _ = ready.send(Ok(SAMPLE_RATE));
    let _ = stop.recv();
    unsafe {
        let _ = AudioQueueStop(queue, 1);
        let _ = AudioQueueDispose(queue, 1);
    }
    drop(state);
}
