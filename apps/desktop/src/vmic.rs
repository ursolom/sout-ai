//! Virtual microphone output: phone audio into a Windows cable.
//!
//! Windows only shows a microphone to Meet/Discord when a driver
//! creates one, and a kernel driver needs Microsoft signing we do
//! not have yet. The practical route today is VB-CABLE, a signed
//! virtual cable: we render the phone audio into "CABLE Input" and
//! every app records from "CABLE Output" like a real microphone.
//! When the cable is missing we say so plainly and point at the
//! installer instead of failing silently.
//!
//! Latency: one small ring (about 20 ms of audio) between the UDP
//! receiver and the WASAPI callback. The callback never blocks; an
//! empty ring renders silence, a full ring drops the oldest audio.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Shared sample ring, 48 kHz mono float. The receiver pushes,
/// the audio callback pops. Bounded so a stalled device can never
/// grow memory or add unbounded delay.
pub type SampleRing = Arc<Mutex<VecDeque<f32>>>;

const RING_CAPACITY: usize = 48_000 / 5; // 200 ms ceiling, ~20 ms typical.

pub fn new_ring() -> SampleRing {
    Arc::new(Mutex::new(VecDeque::with_capacity(RING_CAPACITY)))
}

/// Pushes one 16 kHz PCM frame, upsampled to 48 kHz by linear
/// interpolation. Exact 3:1 ratio, no filter delay worth naming.
pub fn push_frame(ring: &SampleRing, frame: &[u8]) {
    let mut samples = Vec::with_capacity(frame.len() / 2);
    let mut index = 0;
    while index + 1 < frame.len() {
        samples.push(i16::from_le_bytes([frame[index], frame[index + 1]]) as f32 / 32768.0);
        index += 2;
    }
    if samples.is_empty() {
        return;
    }
    if let Ok(mut ring) = ring.lock() {
        for (i, sample) in samples.iter().enumerate() {
            let next = samples.get(i + 1).copied().unwrap_or(*sample);
            for step in 0..3 {
                let value = sample + (next - sample) * step as f32 / 3.0;
                if ring.len() >= RING_CAPACITY {
                    ring.pop_front();
                }
                ring.push_back(value);
            }
        }
    }
}

/// What the UI should tell the user about the virtual microphone.
// Live is only constructed on Windows; other platforms report Missing.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum MicStatus {
    /// Cable found, streaming, and set as the default microphone:
    /// Meet and Discord will hear the phone without any picking.
    Live(String),
    /// Cable found and streaming, but Windows would not make it
    /// the default. The user picks CABLE Output by hand; the UI
    /// must say so instead of promising a default that is not.
    NotDefault(String),
    /// No cable installed; guidance text for the user.
    Missing(String),
}

/// A running virtual-microphone feed. Dropping it stops the stream
/// and restores the previous default microphone.
pub struct VirtualMic {
    #[cfg(windows)]
    _stream: cpal::Stream,
    #[cfg(windows)]
    previous_default: Option<String>,
}

impl Drop for VirtualMic {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(previous) = self.previous_default.take() {
            let _ = windows_default::set_default_capture(&previous);
        }
    }
}

/// Starts feeding `ring` into the virtual cable, if one exists.
/// Never errors the session: dictation stats still work without it,
/// the status line explains what is missing.
pub fn start(ring: SampleRing) -> (Option<VirtualMic>, MicStatus) {
    #[cfg(windows)]
    {
        windows_impl::start(ring)
    }
    #[cfg(not(windows))]
    {
        let _ = ring;
        (
            None,
            MicStatus::Missing("المايك الافتراضي متاح على Windows بس".into()),
        )
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{MicStatus, SampleRing, VirtualMic};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    pub fn start(ring: SampleRing) -> (Option<VirtualMic>, MicStatus) {
        let host = cpal::default_host();
        let devices = match host.output_devices() {
            Ok(devices) => devices,
            Err(_) => return missing(),
        };
        // VB-CABLE's render side is "CABLE Input"; apps record the
        // matching "CABLE Output". Match loosely: names localize.
        let cable = devices.into_iter().find(|device| {
            device
                .description()
                .map(|d| d.name().to_lowercase().contains("cable input"))
                .unwrap_or(false)
        });
        let Some(cable) = cable else {
            return missing();
        };
        let config = match cable.default_output_config() {
            Ok(config) => config,
            Err(_) => return missing(),
        };
        let channels = config.channels() as usize;
        let stream_config: cpal::StreamConfig = config.into();
        // Small WASAPI buffer: 480 frames is 10 ms at 48 kHz. If the
        // device refuses, cpal falls back to its default period.
        let mut stream_config = stream_config;
        stream_config.buffer_size = cpal::BufferSize::Fixed(480);

        let callback_ring = ring.clone();
        let stream = cable.build_output_stream(
            stream_config,
            move |data: &mut [f32], _| {
                if let Ok(mut ring) = callback_ring.lock() {
                    for frame in data.chunks_mut(channels) {
                        let sample = ring.pop_front().unwrap_or(0.0);
                        for channel in frame {
                            *channel = sample;
                        }
                    }
                } else {
                    data.fill(0.0);
                }
            },
            |_| {},
            None,
        );
        let stream = match stream {
            Ok(stream) => stream,
            Err(_) => return missing(),
        };
        if stream.play().is_err() {
            return missing();
        }

        // Make the cable the default microphone for this session,
        // remembering what was default so we can put it back. The
        // two outcomes are reported apart: "streaming and default"
        // and "streaming, pick it yourself" feel identical from
        // here and completely different inside Meet.
        let (became_default, previous_default, default_name) =
            super::windows_default::make_cable_default();
        let status = if became_default {
            // Name the endpoint Windows actually reports as the
            // default now, read back after the switch. The UI
            // shows it verbatim so a screenshot of SŌT can be
            // compared with what Meet or Discord displays.
            let name = default_name.unwrap_or_else(|| "CABLE Output".into());
            MicStatus::Live(format!(
                "المايك الافتراضي شغال: {name} — Meet وDiscord هيسمعوا موبايلك"
            ))
        } else {
            MicStatus::NotDefault("المايك شغال بس مش الافتراضي: اختر CABLE Output بنفسك".into())
        };
        (
            Some(VirtualMic {
                _stream: stream,
                previous_default,
            }),
            status,
        )
    }

    fn missing() -> (Option<VirtualMic>, MicStatus) {
        (
            None,
            MicStatus::Missing(
                "عشان صوتك يظهر كمايك في Meet وDiscord، ثبّت VB-CABLE \
                 المجاني من vb-cable.com وشغّل التثبيت كمسؤول، وبعدين أعد تشغيل صوت"
                    .into(),
            ),
        )
    }
}

/// Default-microphone switching through the undocumented but
/// stable PolicyConfig COM interface, the same route every audio
/// switcher on Windows uses. Failures are soft: the user can still
/// pick CABLE Output inside Meet/Discord manually.
#[cfg(windows)]
mod windows_default {
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eMultimedia, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    // IPolicyConfig, defined by hand because the windows crate does
    // not ship this undocumented interface. Only SetDefaultEndpoint
    // (vtable slot 13) is ever called; the rest are placeholders
    // that must keep their slots.
    #[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    unsafe trait IPolicyConfig: windows::core::IUnknown {
        unsafe fn get_mix_format(&self) -> windows::core::HRESULT;
        unsafe fn get_device_format(&self) -> windows::core::HRESULT;
        unsafe fn reset_device_format(&self) -> windows::core::HRESULT;
        unsafe fn set_device_format(&self) -> windows::core::HRESULT;
        unsafe fn get_processing_period(&self) -> windows::core::HRESULT;
        unsafe fn set_processing_period(&self) -> windows::core::HRESULT;
        unsafe fn get_share_mode(&self) -> windows::core::HRESULT;
        unsafe fn set_share_mode(&self) -> windows::core::HRESULT;
        unsafe fn get_property_value(&self) -> windows::core::HRESULT;
        unsafe fn set_property_value(&self) -> windows::core::HRESULT;
        unsafe fn set_default_endpoint(
            &self,
            device_id: PCWSTR,
            role: i32,
        ) -> windows::core::HRESULT;
        unsafe fn set_endpoint_visibility(&self) -> windows::core::HRESULT;
    }

    const POLICY_CONFIG_CLSID: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

    fn enumerator() -> Option<IMMDeviceEnumerator> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()
        }
    }

    fn endpoint_id(device: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
        unsafe {
            let id = device.GetId().ok()?;
            let text = id.to_string().ok()?;
            windows::Win32::System::Com::CoTaskMemFree(Some(id.0 as *const _));
            Some(text)
        }
    }

    fn friendly_name(device: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
        use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
        use windows::Win32::System::Com::STGM_READ;
        unsafe {
            let store = device.OpenPropertyStore(STGM_READ).ok()?;
            let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
            value.Anonymous.Anonymous.Anonymous.pwszVal.to_string().ok()
        }
    }

    /// Sets CABLE Output as default capture device for all roles.
    ///
    /// Returns whether the switch actually happened, plus the
    /// previous default's id for later restore. The two are kept
    /// apart because "no previous default existed" and "Windows
    /// refused the switch" need different words in the UI, even
    /// though both leave nothing to restore.
    pub fn make_cable_default() -> (bool, Option<String>, Option<String>) {
        let Some(enumerator) = enumerator() else {
            return (false, None, None);
        };
        let previous = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .ok()
                .and_then(|device| endpoint_id(&device))
        };
        let cable_id = unsafe {
            let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            else {
                return (false, None, None);
            };
            let Ok(count) = collection.GetCount() else {
                return (false, None, None);
            };
            let mut found = None;
            for index in 0..count {
                if let Ok(device) = collection.Item(index) {
                    if friendly_name(&device)
                        .map(|name| name.to_lowercase().contains("cable output"))
                        .unwrap_or(false)
                    {
                        found = endpoint_id(&device);
                        break;
                    }
                }
            }
            match found {
                Some(id) => id,
                None => return (false, None, None),
            }
        };
        if !set_default_capture(&cable_id) {
            return (false, None, None);
        }
        // Read the default back instead of trusting the switch:
        // PolicyConfig can report success while another app or a
        // policy keeps a different endpoint in front. Only a
        // read-back that names the cable counts as "default".
        let current = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .ok()
                .and_then(|device| friendly_name(&device))
        };
        let verified = current
            .as_deref()
            .map(|name| name.to_lowercase().contains("cable output"))
            .unwrap_or(false);
        (verified, previous, current)
    }

    pub fn set_default_capture(device_id: &str) -> bool {
        let wide: Vec<u16> = device_id.encode_utf16().chain([0]).collect();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let policy: Result<IPolicyConfig, _> =
                CoCreateInstance(&POLICY_CONFIG_CLSID, None, CLSCTX_ALL);
            let Ok(policy) = policy else {
                return false;
            };
            // All three roles, so Meet (communications) and Discord
            // (console/multimedia) both land on the cable.
            [eConsole, eMultimedia, eCommunications].iter().all(|role| {
                policy
                    .set_default_endpoint(PCWSTR(wide.as_ptr()), role.0)
                    .is_ok()
            })
        }
    }
}
