use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::mem::{ManuallyDrop, size_of};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{
    BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Variant::VT_BLOB;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
#[cfg(target_os = "windows")]
use windows_core::{Interface, PCWSTR, implement};

const TARGET_SAMPLE_RATE: u32 = 48_000;
const TARGET_CHANNELS: u16 = 2;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioCapabilities {
    pub process: bool,
    pub system: bool,
    pub system_excludes_self: bool,
    pub process_include: bool,
    pub process_exclude: bool,
    pub session_mixer: bool,
    pub endpoint_select: bool,
    pub system_loopback_mode: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioAvailability {
    pub available: bool,
    pub backend: &'static str,
    pub capabilities: NativeAudioCapabilities,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioStartOptions {
    pub target_pid: Option<u32>,
    pub include_process_tree: Option<bool>,
    pub win_capture_scope: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioStartResult {
    pub capture_id: String,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioEndPayload {
    pub capture_id: String,
    pub reason: String,
    pub detail: Option<String>,
}

struct AudioSession {
    stop: Arc<AtomicBool>,
    #[cfg(target_os = "windows")]
    stop_event: isize,
}

static NEXT_AUDIO_ID: AtomicU64 = AtomicU64::new(1);
static AUDIO_SESSIONS: OnceLock<Mutex<HashMap<String, AudioSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, AudioSession>> {
    AUDIO_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[tauri::command]
pub fn native_audio_get_availability() -> NativeAudioAvailability {
    #[cfg(target_os = "windows")]
    {
        NativeAudioAvailability {
            available: true,
            backend: "win-process-loopback",
            capabilities: NativeAudioCapabilities {
                process: true,
                system: true,
                system_excludes_self: true,
                process_include: true,
                process_exclude: true,
                session_mixer: false,
                endpoint_select: false,
                system_loopback_mode: "process-exclude",
            },
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        NativeAudioAvailability {
            available: false,
            backend: "unsupported",
            capabilities: NativeAudioCapabilities {
                process: false,
                system: false,
                system_excludes_self: false,
                process_include: false,
                process_exclude: false,
                session_mixer: false,
                endpoint_select: false,
                system_loopback_mode: "unavailable",
            },
        }
    }
}

#[tauri::command]
pub fn native_audio_resolve_pid(source_id: String) -> Option<u32> {
    #[cfg(target_os = "windows")]
    {
        let rest = source_id.strip_prefix("window:")?;
        let hwnd_str = rest.split(':').next()?;
        let hwnd_val: isize = hwnd_str.parse().ok()?;
        let hwnd = HWND(hwnd_val as *mut std::ffi::c_void);
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid > 0 { Some(pid) } else { None }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = source_id;
        None
    }
}

#[tauri::command]
pub fn native_audio_stop(capture_id: Option<String>) {
    let mut map = sessions().lock().unwrap_or_else(|p| p.into_inner());
    let to_stop: Vec<AudioSession> = if let Some(id) = capture_id {
        map.remove(&id).into_iter().collect()
    } else {
        map.drain().map(|(_, s)| s).collect()
    };
    for s in to_stop {
        s.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "windows")]
        unsafe {
            if s.stop_event != 0 {
                let _ = SetEvent(HANDLE(s.stop_event as *mut std::ffi::c_void));
            }
        }
    }
}

#[tauri::command]
pub fn native_audio_start(
    app: AppHandle,
    options: NativeAudioStartOptions,
    on_frame: Channel<InvokeResponseBody>,
) -> Result<NativeAudioStartResult, String> {
    // Stop any previous active native audio session (Fluxer only streams one share audio at a time)
    native_audio_stop(None);

    let capture_id = format!("tauri-audio-{}", NEXT_AUDIO_ID.fetch_add(1, Ordering::Relaxed));

    #[cfg(target_os = "windows")]
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_event_handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        let stop_event_raw = stop_event_handle.0 as isize;

        let scope = options.win_capture_scope.as_deref().unwrap_or("");
        let (target_pid, include_tree) = if scope == "process" {
            if let Some(pid) = options.target_pid.filter(|&p| p > 0) {
                (pid, options.include_process_tree.unwrap_or(true))
            } else {
                (std::process::id(), false)
            }
        } else if scope == "system" || options.target_pid.is_none() {
            // Exclude our own Fluxer + WebView2 process tree so participants don't hear themselves
            (std::process::id(), false)
        } else if let Some(pid) = options.target_pid.filter(|&p| p > 0) {
            (pid, options.include_process_tree.unwrap_or(true))
        } else {
            (std::process::id(), false)
        };

        {
            let mut map = sessions().lock().unwrap_or_else(|p| p.into_inner());
            map.insert(
                capture_id.clone(),
                AudioSession {
                    stop: stop.clone(),
                    stop_event: stop_event_raw,
                },
            );
        }

        let id_clone = capture_id.clone();
        std::thread::Builder::new()
            .name(format!("fluxer-wasapi-{}", capture_id))
            .spawn(move || {
                let res = run_wasapi_loopback(
                    target_pid,
                    include_tree,
                    stop.clone(),
                    stop_event_raw,
                    &on_frame,
                );
                unsafe {
                    let _ = CloseHandle(HANDLE(stop_event_raw as *mut std::ffi::c_void));
                }
                {
                    let mut map = sessions().lock().unwrap_or_else(|p| p.into_inner());
                    map.remove(&id_clone);
                }
                let (reason, detail) = match res {
                    Ok(()) => ("stopped".to_string(), None),
                    Err(e) => ("addon-error".to_string(), Some(e)),
                };
                let _ = app.emit(
                    "native-audio-end",
                    NativeAudioEndPayload {
                        capture_id: id_clone,
                        reason,
                        detail,
                    },
                );
            })
            .map_err(|e| format!("Failed to spawn audio thread: {e}"))?;

        Ok(NativeAudioStartResult {
            capture_id,
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
        })
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, options, on_frame, capture_id);
        Err("Native audio capture is only supported on Windows".to_string())
    }
}

#[cfg(target_os = "windows")]
mod wasapi_win {
    use super::*;
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;

    struct CompletionShared {
        done_event: HANDLE,
        result: Mutex<Option<Result<IAudioClient, i32>>>,
    }

    #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
    struct CompletionHandler {
        shared: Arc<CompletionShared>,
    }

    impl IAgileObject_Impl for CompletionHandler_Impl {}

    impl IActivateAudioInterfaceCompletionHandler_Impl for CompletionHandler_Impl {
        fn ActivateCompleted(
            &self,
            operation: windows_core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows_core::Result<()> {
            let outcome = unsafe {
                let Some(op) = operation.as_ref() else {
                    return Ok(());
                };
                let mut activate_hr = windows_core::HRESULT(0);
                let mut unknown_raw: Option<windows_core::IUnknown> = None;
                let method_hr = op.GetActivateResult(&mut activate_hr, &mut unknown_raw);
                if let Err(err) = method_hr {
                    Err(err.code().0)
                } else if activate_hr.0 < 0 {
                    Err(activate_hr.0)
                } else if let Some(unknown) = unknown_raw {
                    match unknown.cast::<IAudioClient>() {
                        Ok(client) => Ok(client),
                        Err(err) => Err(err.code().0),
                    }
                } else {
                    Err(-1)
                }
            };
            {
                let mut slot = self.shared.result.lock().unwrap_or_else(|p| p.into_inner());
                *slot = Some(outcome);
            }
            unsafe {
                let _ = SetEvent(self.shared.done_event);
            }
            Ok(())
        }
    }

    pub fn run_wasapi_loopback(
        target_pid: u32,
        include_tree: bool,
        stop: Arc<AtomicBool>,
        stop_event_raw: isize,
        on_frame: &Channel<InvokeResponseBody>,
    ) -> Result<(), String> {
        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_owned = com_hr.is_ok();
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _com = ComGuard(com_owned);

        let stop_event = HANDLE(stop_event_raw as *mut std::ffi::c_void);
        let done_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW(done) failed: {e}"))?;
        struct HandleGuard(HANDLE);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _done_guard = HandleGuard(done_event);

        let loopback_mode = if include_tree {
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
        } else {
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
        };

        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: target_pid,
                    ProcessLoopbackMode: loopback_mode,
                },
            },
        };

        let prop_variant = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
                        },
                    },
                }),
            },
        };

        let shared = Arc::new(CompletionShared {
            done_event,
            result: Mutex::new(None),
        });
        let handler: IActivateAudioInterfaceCompletionHandler = CompletionHandler {
            shared: shared.clone(),
        }
        .into();

        let _operation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&prop_variant),
                &handler,
            )
        }
        .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?;

        let wait = unsafe { WaitForMultipleObjects(&[done_event, stop_event], false, INFINITE) };
        if wait.0 == WAIT_OBJECT_0.0 + 1 {
            return Ok(());
        }
        if wait != WAIT_OBJECT_0 {
            return Err(format!("WaitForMultipleObjects failed: {}", wait.0));
        }

        let client = shared
            .result
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .ok_or_else(|| "Activation completed without result".to_string())?
            .map_err(|hr| format!("GetActivateResult failed: hr=0x{:08x}", hr as u32))?;

        let block_align = TARGET_CHANNELS * 4;
        let avg_bytes = TARGET_SAMPLE_RATE * u32::from(block_align);
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: TARGET_CHANNELS,
                nSamplesPerSec: TARGET_SAMPLE_RATE,
                nAvgBytesPerSec: avg_bytes,
                nBlockAlign: block_align,
                wBitsPerSample: 32,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: 0x3,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        };

        let stream_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        let format_ptr = (&format as *const WAVEFORMATEXTENSIBLE).cast::<WAVEFORMATEX>();
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    stream_flags,
                    0,
                    0,
                    &*format_ptr,
                    None,
                )
                .map_err(|e| format!("AudioClient::Initialize failed: {e}"))?;
        }

        let buffer_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW(buffer) failed: {e}"))?;
        let _buf_guard = HandleGuard(buffer_event);

        unsafe {
            client
                .SetEventHandle(buffer_event)
                .map_err(|e| format!("SetEventHandle failed: {e}"))?;
        }

        let capture: IAudioCaptureClient = unsafe {
            client
                .GetService()
                .map_err(|e| format!("GetService(IAudioCaptureClient) failed: {e}"))?
        };

        unsafe {
            client
                .Start()
                .map_err(|e| format!("AudioClient::Start failed: {e}"))?;
        }

        let start_instant = std::time::Instant::now();
        let handles = [buffer_event, stop_event];
        const BATCH_TARGET_BYTES: usize = 7680; // ~20ms @ 48kHz stereo f32
        let mut batch: Vec<u8> = Vec::with_capacity(8 + BATCH_TARGET_BYTES * 2);
        batch.extend_from_slice(&0u64.to_le_bytes());

        while !stop.load(Ordering::Relaxed) {
            let w = unsafe { WaitForMultipleObjects(&handles, false, 200) };
            if w.0 == WAIT_OBJECT_0.0 + 1 {
                break;
            }
            loop {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let packet_frames = unsafe { capture.GetNextPacketSize().unwrap_or(0) };
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                let hr = unsafe {
                    capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                };
                if hr.is_err() {
                    break;
                }
                if num_frames > 0 {
                    let byte_len = (num_frames as usize) * (block_align as usize);
                    if batch.len() == 8 {
                        let ts_us = start_instant.elapsed().as_micros() as u64;
                        batch[..8].copy_from_slice(&ts_us.to_le_bytes());
                    }
                    let prev_len = batch.len();
                    batch.resize(prev_len + byte_len, 0);
                    if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) == 0 && !data_ptr.is_null() {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                data_ptr,
                                batch[prev_len..].as_mut_ptr(),
                                byte_len,
                            );
                        }
                    }
                    if batch.len() >= 8 + BATCH_TARGET_BYTES {
                        let pkt = std::mem::replace(
                            &mut batch,
                            Vec::with_capacity(8 + BATCH_TARGET_BYTES * 2),
                        );
                        batch.extend_from_slice(&0u64.to_le_bytes());
                        let _ = on_frame.send(InvokeResponseBody::Raw(pkt));
                    }
                }
                unsafe {
                    let _ = capture.ReleaseBuffer(num_frames);
                }
            }
        }

        unsafe {
            let _ = client.Stop();
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
use wasapi_win::run_wasapi_loopback;
