//! The sound of a video (see video): what one Studio plays, and no other program, taken as it plays
//! with WASAPI's process loopback (Windows 10 2004 on) and laid on the video's timeline.

use std::mem::ManuallyDrop;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::ERROR_TIMEOUT;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::BLOB;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Interface, Ref, Result, implement};

/// Samples a second, and the channels of each: what Windows converts Studio's sound to, and what
/// the AAC encoder takes.
pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
/// One moment of sound: its left and right sample.
pub type Sample = [f32; CHANNELS as usize];
/// 100 ns units in a second, as Windows counts both streams' time.
const SECOND: i64 = 10_000_000;
/// How much sound Windows holds between two `collect`s, in 100 ns units: far longer than a frame
/// takes to encode.
const BUFFER: i64 = 2 * SECOND;
/// How far a packet may sit from the end of the one before, in samples, and still follow it without a
/// gap: its time is only good to a few milliseconds, and filling such a gap would click.
const SLACK: i64 = RATE as i64 / 100;

/// The loudest a sample can be and still be silence: too small for the video's 16 bits.
const SILENCE: f32 = 1.0 / 32_768.0;
/// How long Windows may take to start listening.
const ANSWER: Duration = Duration::from_secs(3);

/// Now, on the clock Windows stamps sound with, in 100 ns units.
pub fn now() -> i64 {
    let (mut count, mut frequency) = (0, 0);
    // SAFETY: valid out pointers; neither fails on any Windows Hangar runs on.
    let _ = unsafe { QueryPerformanceCounter(&mut count).and(QueryPerformanceFrequency(&mut frequency)) };
    (i128::from(count) * i128::from(SECOND) / i128::from(frequency.max(1))) as i64
}

/// The sound on a video's timeline, which starts at `start` (see `now`).
pub struct Track {
    start: i64,
    samples: Vec<Sample>,
}

impl Track {
    pub fn new(start: i64) -> Track {
        Track { start, samples: Vec::new() }
    }

    /// Lay a packet that played `at` (see `now`; right after the last one without) on the timeline:
    /// silence fills a gap before it, and what came before the start or overlaps is left out.
    pub fn add(&mut self, at: Option<i64>, packet: &[Sample]) {
        let end = self.samples.len() as i64;
        let place = at.map_or(end, |at| (at - self.start) * i64::from(RATE) / SECOND);
        let place = if (place - end).abs() <= SLACK { end } else { place };
        if place > end {
            self.samples.resize(place as usize, [0.0; 2]);
        }
        let skip = (end - place).max(0) as usize;
        self.samples.extend(packet.iter().skip(skip));
    }

    /// The samples from `from` up to `to`, silent where nothing played.
    pub fn span(&mut self, from: usize, to: usize) -> &[Sample] {
        if self.samples.len() < to {
            self.samples.resize(to, [0.0; 2]);
        }
        &self.samples[from.min(to)..to]
    }

    /// Whether nothing was heard at all.
    pub fn silent(&self) -> bool {
        self.samples.iter().flatten().all(|side| side.abs() < SILENCE)
    }
}

/// Listens to what a process and the ones it started play. Needs COM on its thread.
pub struct Listener {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    gain: f32,
}

impl Listener {
    /// Hear `pid`, made `gain` times as loud.
    pub fn start(pid: u32, gain: f32) -> Result<Listener> {
        let client = activate(pid)?;
        let align = size_of::<Sample>() as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
        // SAFETY: plain COM calls on a live client, with a format that outlives them.
        unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)?;
            let capture = client.GetService::<IAudioCaptureClient>()?;
            client.Start()?;
            Ok(Listener { client, capture, gain })
        }
    }

    /// Lay what played since the last call on `track`.
    pub fn collect(&self, track: &mut Track) -> Result<()> {
        // SAFETY: a packet's samples are read before ReleaseBuffer gives them back.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut count, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0);
                self.capture.GetBuffer(&mut data, &mut count, &mut flags, None, Some(&mut at))?;
                let timed = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                let at = timed.then_some(at as i64);
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    track.add(at, &vec![[0.0; 2]; count as usize]);
                } else {
                    let heard = std::slice::from_raw_parts(data as *const Sample, count as usize);
                    track.add(at, &heard.iter().map(|sample| sample.map(|side| side * self.gain)).collect::<Vec<_>>());
                }
                self.capture.ReleaseBuffer(count)?;
            }
        }
        Ok(())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: a plain call on a live client.
        let _ = unsafe { self.client.Stop() };
    }
}

/// The audio client that hears `pid` and the processes it started.
fn activate(pid: u32) -> Result<IAudioClient> {
    let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    });
    let blob = BLOB { cbSize: size_of_val(&*params) as u32, pBlobData: (&raw mut *params).cast() };
    // Dropping the PROPVARIANT would have COM free its blob, which is `params`.
    let variant = Box::new(ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 { blob },
                ..Default::default()
            }),
        },
    }));
    let (done, wait) = channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
    // SAFETY: `variant` and the `params` it points to live until Windows answers, or for good when it
    // does not in time.
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&**variant),
            &handler,
        )?;
        if wait.recv_timeout(ANSWER).is_err() {
            std::mem::forget((params, variant));
            return Err(ERROR_TIMEOUT.into());
        }
        let (mut result, mut client) = (windows::core::HRESULT(0), None);
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        client.ok_or_else(windows::core::Error::empty)?.cast()
    }
}

/// Told by Windows, on a thread of its own, that the audio client is ready.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_land_where_they_played_without_clicks_between_them() {
        // Packets of 10 ms, all of one value, on a timeline that starts at 1 s.
        let packet = |value| [[value; 2]; 480];
        let at = |millis: i64| Some(SECOND + millis * SECOND / 1000);
        let mut track = Track::new(SECOND);
        track.add(at(-30), &packet(1.0));
        assert_eq!(track.samples.len(), 0, "from before the start");
        track.add(at(0), &packet(2.0));
        // 2 ms late, and one Windows has no time for: both follow right on.
        track.add(at(12), &packet(3.0));
        track.add(None, &packet(4.0));
        // After a pause of 70 ms, and one that overlaps it by 15 ms.
        track.add(at(100), &packet(5.0));
        track.add(at(95), &[[6.0; 2]; 960]);
        let runs: Vec<(f32, usize)> = track.samples.chunk_by(|a, b| a == b).map(|run| (run[0][0], run.len())).collect();
        assert_eq!(runs, [(2.0, 480), (3.0, 480), (4.0, 480), (0.0, 3360), (5.0, 480), (6.0, 240)]);
        assert!(!track.silent());
        // Silence up to where the video is, and a packet that comes too late for it is left out.
        assert_eq!(track.span(5520, 6000), [[0.0; 2]; 480]);
        track.add(at(110), &packet(7.0));
        assert_eq!(track.samples.len(), 6000);
    }
}
