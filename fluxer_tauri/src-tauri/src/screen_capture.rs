use base64::Engine as _;
use serde::Serialize;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartScreenCaptureResult {
    pub session_id: u64,
    pub ws_port: u16,
    pub ws_token: String,
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, val) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

struct FrameSink {
    ws_stream: Arc<Mutex<Option<TcpStream>>>,
    channel: Channel<InvokeResponseBody>,
}

impl FrameSink {
    fn has_ws(&self) -> bool {
        self.ws_stream.lock().unwrap().is_some()
    }

    fn send_packet(&self, pkt: Vec<u8>) -> bool {
        {
            let mut guard = self.ws_stream.lock().unwrap();
            if let Some(stream) = guard.as_mut() {
                let len = pkt.len();
                let mut hdr = [0u8; 10];
                let hdr_len = if len < 126 {
                    hdr[0] = 0x82;
                    hdr[1] = len as u8;
                    2
                } else if len <= 65535 {
                    hdr[0] = 0x82;
                    hdr[1] = 126;
                    hdr[2..4].copy_from_slice(&(len as u16).to_be_bytes());
                    4
                } else {
                    hdr[0] = 0x82;
                    hdr[1] = 127;
                    hdr[2..10].copy_from_slice(&(len as u64).to_be_bytes());
                    10
                };
                if stream.write_all(&hdr[..hdr_len]).is_ok() && stream.write_all(&pkt).is_ok() {
                    return true;
                }
                eprintln!("[FluxerTauriCapture] WS write failed, falling back to Channel");
                *guard = None;
            }
        }
        self.channel.send(InvokeResponseBody::Raw(pkt)).is_ok()
    }
}

fn spawn_ws_accept_thread(
    listener: TcpListener,
    expected_token: String,
    stop: Arc<AtomicBool>,
    ws_stream: Arc<Mutex<Option<TcpStream>>>,
) {
    std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(1000)));
                    let mut reader = BufReader::new(&stream);
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).is_err() {
                        continue;
                    }
                    let token_ok = request_line.contains(&expected_token);
                    let mut ws_key = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                                ws_key = Some(v.trim().to_string());
                            }
                        }
                    }
                    if !token_ok {
                        continue;
                    }
                    if let Some(key) = ws_key {
                        let mut concat = key;
                        concat.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                        let accept = base64::engine::general_purpose::STANDARD
                            .encode(sha1_digest(concat.as_bytes()));
                        let resp = format!(
                            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                        );
                        let mut s = stream;
                        if s.write_all(resp.as_bytes()).is_ok() {
                            eprintln!("[FluxerTauriCapture] WS client connected");
                            *ws_stream.lock().unwrap() = Some(s);
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
}

#[derive(Clone)]
struct CaptureConfig {
    session_id: u64,
    stop: Arc<AtomicBool>,
    max_width: Arc<AtomicI32>,
    max_height: Arc<AtomicI32>,
    fps: Arc<AtomicU32>,
    frames_sent: Arc<AtomicU64>,
    frames_acked: Arc<AtomicU64>,
}

#[derive(Default)]
pub struct ScreenCaptureState {
    next_id: AtomicU64,
    active: Mutex<Option<CaptureConfig>>,
}

impl ScreenCaptureState {
    pub fn stop_session(&self, session_id: Option<u64>) {
        let mut guard = self.active.lock().unwrap();
        let should_stop = match (&*guard, session_id) {
            (Some(cfg), Some(id)) => cfg.session_id == id,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_stop {
            if let Some(cfg) = guard.take() {
                cfg.stop.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn update(
        &self,
        session_id: Option<u64>,
        max_width: Option<i32>,
        max_height: Option<i32>,
        fps: Option<u32>,
    ) {
        if let Some(cfg) = self.active.lock().unwrap().as_ref() {
            if session_id.is_some_and(|id| id != cfg.session_id) {
                return;
            }
            if let Some(w) = max_width {
                cfg.max_width.store(w.clamp(320, 5120), Ordering::Relaxed);
            }
            if let Some(h) = max_height {
                cfg.max_height.store(h.clamp(240, 2160), Ordering::Relaxed);
            }
            if let Some(f) = fps {
                cfg.fps.store(f.clamp(5, 120), Ordering::Relaxed);
            }
        }
    }

    pub fn ack_frame(&self, session_id: Option<u64>) {
        if let Some(cfg) = self.active.lock().unwrap().as_ref() {
            if session_id.is_none_or(|id| id == 0 || id == cfg.session_id) {
                let sent = cfg.frames_sent.load(Ordering::Relaxed);
                cfg.frames_acked.store(sent, Ordering::Relaxed);
            }
        }
    }

    fn allocate_and_replace(
        &self,
        max_width: i32,
        max_height: i32,
        fps: u32,
    ) -> CaptureConfig {
        let session_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let next = CaptureConfig {
            session_id,
            stop: Arc::new(AtomicBool::new(false)),
            max_width: Arc::new(AtomicI32::new(max_width)),
            max_height: Arc::new(AtomicI32::new(max_height)),
            fps: Arc::new(AtomicU32::new(fps)),
            frames_sent: Arc::new(AtomicU64::new(0)),
            frames_acked: Arc::new(AtomicU64::new(0)),
        };
        let mut guard = self.active.lock().unwrap();
        if let Some(old) = guard.take() {
            old.stop.store(true, Ordering::Relaxed);
        }
        *guard = Some(next.clone());
        next
    }
}

#[cfg(target_os = "windows")]
struct HighResSleeper {
    timer: windows::Win32::Foundation::HANDLE,
}

#[cfg(target_os = "windows")]
impl HighResSleeper {
    fn new() -> Self {
        use windows::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW,
        };
        use windows_core::PCWSTR;
        // TIMER_ALL_ACCESS = 0x1F0003
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                0x1F0003,
            )
        }
        .unwrap_or_default();
        Self { timer }
    }

    fn sleep(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if !self.timer.is_invalid() {
            use windows::Win32::System::Threading::{
                INFINITE, SetWaitableTimer, WaitForSingleObject,
            };
            // Negative value = relative time in 100-nanosecond intervals
            let ticks = -((dur.as_nanos() / 100).max(1) as i64);
            unsafe {
                if SetWaitableTimer(self.timer, &ticks, 0, None, None, false).is_ok() {
                    WaitForSingleObject(self.timer, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(dur);
    }
}

#[cfg(target_os = "windows")]
impl Drop for HighResSleeper {
    fn drop(&mut self) {
        if !self.timer.is_invalid() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.timer);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn parse_screen_index(source_id: &str) -> Option<usize> {
    let rest = source_id.strip_prefix("screen:")?;
    rest.split(':').next()?.parse::<usize>().ok()
}

#[cfg(target_os = "windows")]
fn parse_window_hwnd(source_id: &str) -> Option<usize> {
    let rest = source_id.strip_prefix("window:")?;
    rest.split(':').next()?.parse::<usize>().ok()
}

#[cfg(target_os = "windows")]
fn resolve_monitor(index: usize) -> Option<(windows::Win32::Graphics::Gdi::HMONITOR, i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    use windows_core::BOOL;

    type MonEntry = (HMONITOR, i32, i32, i32, i32);

    unsafe extern "system" fn enum_mon(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<MonEntry>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
            let w = info.rcMonitor.right - info.rcMonitor.left;
            let h = info.rcMonitor.bottom - info.rcMonitor.top;
            list.push((hmon, info.rcMonitor.left, info.rcMonitor.top, w, h));
        }
        BOOL(1)
    }

    let mut monitors: Vec<MonEntry> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_mon),
            LPARAM(&mut monitors as *mut Vec<MonEntry> as isize),
        );
    }
    monitors.get(index).copied().or_else(|| monitors.first().copied())
}

#[cfg(target_os = "windows")]
fn fit_dimensions(src_w: i32, src_h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    if src_w <= 0 || src_h <= 0 {
        return (1280, 720);
    }
    let scale_w = max_w as f64 / src_w as f64;
    let scale_h = max_h as f64 / src_h as f64;
    let scale = scale_w.min(scale_h).min(1.0);
    let mut w = ((src_w as f64 * scale).round() as i32).max(2);
    let mut h = ((src_h as f64 * scale).round() as i32).max(2);
    if w % 2 != 0 {
        w -= 1;
    }
    if h % 2 != 0 {
        h -= 1;
    }
    (w.max(2), h.max(2))
}

#[cfg(target_os = "windows")]
fn detect_black_bars(
    buf: &[u8],
    width: i32,
    height: i32,
    is_nv12: bool,
) -> Option<(f32, f32, f32, f32)> {
    let min_len = if is_nv12 {
        (width * height) as usize
    } else {
        (width * height * 4) as usize
    };
    if width < 64 || height < 64 || buf.len() < min_len {
        return None;
    }
    let stride = if is_nv12 {
        width as usize
    } else {
        (width * 4) as usize
    };
    let is_dark_px = |x: i32, y: i32| -> bool {
        if is_nv12 {
            let idx = (y as usize) * stride + (x as usize);
            buf[idx] <= 24
        } else {
            let idx = (y as usize) * stride + (x as usize) * 4;
            buf[idx] <= 12 && buf[idx + 1] <= 12 && buf[idx + 2] <= 12
        }
    };
    let max_luma_px = |x: i32, y: i32| -> u8 {
        if is_nv12 {
            let idx = (y as usize) * stride + (x as usize);
            buf[idx]
        } else {
            let idx = (y as usize) * stride + (x as usize) * 4;
            buf[idx].max(buf[idx + 1]).max(buf[idx + 2])
        }
    };

    let sample_xs: [i32; 12] = std::array::from_fn(|i| {
        ((width as f32) * (0.1 + 0.8 * (i as f32) / 11.0)) as i32
    });
    let sample_ys: [i32; 12] = std::array::from_fn(|i| {
        ((height as f32) * (0.1 + 0.8 * (i as f32) / 11.0)) as i32
    });

    // Ensure the center area actually has visible non-black content (skip dark/loading screens)
    let mut center_max = 0u8;
    for &y in &sample_ys[3..9] {
        for &x in &sample_xs[3..9] {
            center_max = center_max.max(max_luma_px(x, y));
        }
    }
    if center_max < 28 {
        return None;
    }

    let is_dark_row = |y: i32| sample_xs.iter().all(|&x| is_dark_px(x, y));
    let is_dark_col = |x: i32| sample_ys.iter().all(|&y| is_dark_px(x, y));

    let mut top = 0i32;
    while top < height / 3 && is_dark_row(top) {
        top += 2;
    }
    let mut bottom = height - 1;
    while bottom > (height * 2) / 3 && is_dark_row(bottom) {
        bottom -= 2;
    }
    let mut left = 0i32;
    while left < width / 3 && is_dark_col(left) {
        left += 2;
    }
    let mut right = width - 1;
    while right > (width * 2) / 3 && is_dark_col(right) {
        right -= 2;
    }

    let x0 = (left as f32) / (width as f32);
    let y0 = (top as f32) / (height as f32);
    let x1 = ((right + 1) as f32) / (width as f32);
    let y1 = ((bottom + 1) as f32) / (height as f32);

    let bar_h = y0 + (1.0 - y1);
    let bar_w = x0 + (1.0 - x1);
    if bar_h < 0.04 && bar_w < 0.04 {
        return None;
    }
    if (x1 - x0) < 0.40 || (y1 - y0) < 0.35 {
        return None;
    }
    Some((
        if bar_w >= 0.04 { x0 } else { 0.0 },
        if bar_h >= 0.04 { y0 } else { 0.0 },
        if bar_w >= 0.04 { x1 } else { 1.0 },
        if bar_h >= 0.04 { y1 } else { 1.0 },
    ))
}

#[cfg(target_os = "windows")]
fn try_run_wgc_capture(
    source_id: &str,
    cfg: &CaptureConfig,
    sink: &FrameSink,
) -> windows_core::Result<bool> {
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
        D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
        D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
        ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
        ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorOutputView,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows_core::Interface;

    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    struct RoGuard;
    impl Drop for RoGuard {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }
    let _ro_guard = RoGuard;

    let interop = windows_core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = if let Some(idx) = parse_screen_index(source_id) {
        let Some((hmon, _, _, _, _)) = resolve_monitor(idx) else {
            return Ok(false);
        };
        unsafe { interop.CreateForMonitor(hmon)? }
    } else if let Some(hwnd_val) = parse_window_hwnd(source_id) {
        unsafe { interop.CreateForWindow(HWND(hwnd_val as *mut _))? }
    } else {
        return Ok(false);
    };

    let mut d3d_device: Option<ID3D11Device> = None;
    let mut d3d_context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut d3d_device),
            None,
            Some(&mut d3d_context),
        )?;
    }
    let d3d_device = d3d_device.unwrap();
    let d3d_context = d3d_context.unwrap();
    let dxgi_device: IDXGIDevice = d3d_device.cast()?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)? };
    let winrt_device: IDirect3DDevice = inspectable.cast()?;

    let mut item_size = item.Size()?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Ok(false);
    }

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item_size,
    )?;
    let session = frame_pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(true);
    let _ = session.SetIsBorderRequired(false);

    let closed_flag = cfg.stop.clone();
    item.Closed(&TypedEventHandler::new(move |_, _| {
        closed_flag.store(true, Ordering::Relaxed);
        Ok(())
    }))?;

    session.StartCapture()?;

    let video_device: ID3D11VideoDevice = d3d_device.cast()?;
    let video_context: ID3D11VideoContext = d3d_context.cast()?;

    let mut vp_enum: Option<ID3D11VideoProcessorEnumerator> = None;
    let mut vp: Option<ID3D11VideoProcessor> = None;
    let mut gpu_out_tex: Option<ID3D11Texture2D> = None;
    let mut gpu_out_view: Option<ID3D11VideoProcessorOutputView> = None;
    let mut staging_texs: Option<[ID3D11Texture2D; 2]> = None;
    let mut staging_idx: usize = 0;
    let mut staging_primed: bool = false;
    let mut cur_src_w = 0i32;
    let mut cur_src_h = 0i32;
    let mut cur_dst_w = 0i32;
    let mut cur_dst_h = 0i32;
    let mut out_is_nv12 = true;
    let mut last_keepalive_save = Instant::now() - Duration::from_secs(1);

    let is_window = parse_window_hwnd(source_id).is_some();
    let mut active_crop: Option<(f32, f32, f32, f32)> = None;
    let mut pending_crop: Option<(f32, f32, f32, f32)> = None;
    let mut pending_crop_hits: u8 = 0;
    let mut frame_counter: u64 = 0;
    let mut last_pkt: Option<Vec<u8>> = None;
    let mut last_send = Instant::now() - Duration::from_secs(1);
    let sleeper = HighResSleeper::new();

    while !cfg.stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let max_w = cfg.max_width.load(Ordering::Relaxed);
        let max_h = cfg.max_height.load(Ordering::Relaxed);
        let fps = cfg.fps.load(Ordering::Relaxed).clamp(5, 120);
        let frame_interval = Duration::from_secs_f64(1.0 / (fps as f64));

        // Backpressure guard: WebSocket TCP handles flow control natively; Channel fallback uses 2-frame ack limit
        let allow_send = if sink.has_ws() {
            true
        } else {
            let in_flight = cfg
                .frames_sent
                .load(Ordering::Relaxed)
                .saturating_sub(cfg.frames_acked.load(Ordering::Relaxed));
            in_flight < 2 || last_send.elapsed() >= Duration::from_millis(250)
        };

        // Drain to latest frame in pool for minimal latency
        let mut latest_frame = None;
        while let Ok(f) = frame_pool.TryGetNextFrame() {
            latest_frame = Some(f);
        }

        if let Some(frame) = latest_frame {
            if !allow_send {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            frame_counter = frame_counter.wrapping_add(1);
            let content_size = frame.ContentSize()?;
            if content_size.Width > 0
                && content_size.Height > 0
                && (content_size.Width != item_size.Width || content_size.Height != item_size.Height)
            {
                item_size = content_size;
                let _ = frame_pool.Recreate(
                    &winrt_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    item_size,
                );
            }

            let surface = frame.Surface()?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
            let src_tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut src_desc) };
            let src_w = src_desc.Width as i32;
            let src_h = src_desc.Height as i32;

            // Every 150 frames (~5s) when cropped, probe uncropped for 1 frame so we can un-crop if content changes
            let probing_uncropped = is_window && active_crop.is_some() && (frame_counter % 150 == 0);
            let eff_crop = if probing_uncropped { None } else { active_crop };

            let (crop_l, crop_t, crop_r, crop_b) = if let Some((x0, y0, x1, y1)) = eff_crop {
                let l = ((src_w as f32) * x0).round() as i32;
                let t = ((src_h as f32) * y0).round() as i32;
                let r = ((src_w as f32) * x1).round() as i32;
                let b = ((src_h as f32) * y1).round() as i32;
                (l.clamp(0, src_w - 4), t.clamp(0, src_h - 4), r.clamp(4, src_w), b.clamp(4, src_h))
            } else {
                (0, 0, src_w, src_h)
            };
            let eff_w = (crop_r - crop_l).max(2);
            let eff_h = (crop_b - crop_t).max(2);
            let (dst_w, dst_h) = fit_dimensions(eff_w, eff_h, max_w, max_h);

            if vp.is_none()
                || cur_src_w != src_w
                || cur_src_h != src_h
                || cur_dst_w != dst_w
                || cur_dst_h != dst_h
            {
                let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputWidth: src_w as u32,
                    InputHeight: src_h as u32,
                    OutputWidth: dst_w as u32,
                    OutputHeight: dst_h as u32,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                    ..Default::default()
                };
                let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc)? };
                let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0)? };

                // Prefer NV12 on GPU (2.67x smaller than BGRA + native WebRTC YUV); fall back to BGRA if unsupported
                let try_create = |fmt| -> windows_core::Result<(
                    ID3D11Texture2D,
                    ID3D11VideoProcessorOutputView,
                    [ID3D11Texture2D; 2],
                )> {
                    let out_desc = D3D11_TEXTURE2D_DESC {
                        Width: dst_w as u32,
                        Height: dst_h as u32,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: fmt,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    };
                    let mut ot: Option<ID3D11Texture2D> = None;
                    unsafe { d3d_device.CreateTexture2D(&out_desc, None, Some(&mut ot))? };
                    let ot = ot.unwrap();

                    let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    let mut ov: Option<ID3D11VideoProcessorOutputView> = None;
                    unsafe {
                        video_device.CreateVideoProcessorOutputView(
                            &ot,
                            &enumerator,
                            &out_view_desc,
                            Some(&mut ov),
                        )?;
                    }

                    let stg_desc = D3D11_TEXTURE2D_DESC {
                        Width: dst_w as u32,
                        Height: dst_h as u32,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: fmt,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..Default::default()
                    };
                    let mut st0: Option<ID3D11Texture2D> = None;
                    let mut st1: Option<ID3D11Texture2D> = None;
                    unsafe {
                        d3d_device.CreateTexture2D(&stg_desc, None, Some(&mut st0))?;
                        d3d_device.CreateTexture2D(&stg_desc, None, Some(&mut st1))?;
                    }
                    Ok((ot, ov.unwrap(), [st0.unwrap(), st1.unwrap()]))
                };
                let (ot, ov, stgs, use_nv12) = match try_create(DXGI_FORMAT_NV12) {
                    Ok((ot, ov, stgs)) => (ot, ov, stgs, true),
                    Err(_) => {
                        let (ot, ov, stgs) = try_create(DXGI_FORMAT_B8G8R8A8_UNORM)?;
                        (ot, ov, stgs, false)
                    }
                };

                out_is_nv12 = use_nv12;
                vp_enum = Some(enumerator);
                vp = Some(processor);
                gpu_out_tex = Some(ot);
                gpu_out_view = Some(ov);
                staging_texs = Some(stgs);
                staging_idx = 0;
                staging_primed = false;
                cur_src_w = src_w;
                cur_src_h = src_h;
                cur_dst_w = dst_w;
                cur_dst_h = dst_h;
            }

            if let (Some(enumerator), Some(processor), Some(_out_t), Some(out_view), Some(stgs)) =
                (&vp_enum, &vp, &gpu_out_tex, &gpu_out_view, &staging_texs)
            {
                let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut in_view = None;
                unsafe {
                    video_device.CreateVideoProcessorInputView(
                        &src_tex,
                        enumerator,
                        &in_view_desc,
                        Some(&mut in_view),
                    )?;
                }

                let src_rect = windows::Win32::Foundation::RECT {
                    left: crop_l,
                    top: crop_t,
                    right: crop_r,
                    bottom: crop_b,
                };
                let dst_rect = windows::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: dst_w,
                    bottom: dst_h,
                };
                let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(in_view),
                    ..Default::default()
                }];
                unsafe {
                    video_context.VideoProcessorSetStreamSourceRect(
                        processor,
                        0,
                        eff_crop.is_some(),
                        Some(&src_rect),
                    );
                    video_context.VideoProcessorSetStreamDestRect(
                        processor,
                        0,
                        true,
                        Some(&dst_rect),
                    );
                    video_context.VideoProcessorSetOutputTargetRect(
                        processor,
                        true,
                        Some(&dst_rect),
                    );
                    let write_stg = &stgs[staging_idx];
                    video_context.VideoProcessorBlt(
                        processor,
                        out_view,
                        0,
                        &streams,
                    )?;
                    std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
                    d3d_context.CopyResource(write_stg, _out_t);
                }

                let read_idx = if staging_primed { 1 - staging_idx } else { staging_idx };
                staging_primed = true;
                staging_idx = 1 - staging_idx;
                let stg_t = &stgs[read_idx];

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                unsafe {
                    d3d_context.Map(stg_t, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                }
                let pitch = mapped.RowPitch as usize;
                let src_ptr = mapped.pData as *const u8;
                let mut pkt = if out_is_nv12 {
                    let y_rows = dst_h as usize;
                    let uv_rows = (dst_h / 2) as usize;
                    let row_w = dst_w as usize;
                    let total = 12 + row_w * (y_rows + uv_rows);
                    let mut buf = vec![0u8; total];
                    buf[..4].copy_from_slice(&(dst_w as u32).to_le_bytes());
                    buf[4..8].copy_from_slice(&(dst_h as u32).to_le_bytes());
                    buf[8..12].copy_from_slice(&1u32.to_le_bytes());
                    if pitch == row_w {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                src_ptr,
                                buf.as_mut_ptr().add(12),
                                row_w * (y_rows + uv_rows),
                            );
                        }
                    } else {
                        for row in 0..(y_rows + uv_rows) {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src_ptr.add(row * pitch),
                                    buf.as_mut_ptr().add(12 + row * row_w),
                                    row_w,
                                );
                            }
                        }
                    }
                    buf
                } else {
                    let row_bytes = (dst_w * 4) as usize;
                    let mut buf = vec![0u8; 12 + row_bytes * (dst_h as usize)];
                    buf[..4].copy_from_slice(&(dst_w as u32).to_le_bytes());
                    buf[4..8].copy_from_slice(&(dst_h as u32).to_le_bytes());
                    buf[8..12].copy_from_slice(&0u32.to_le_bytes());
                    if pitch == row_bytes {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                src_ptr,
                                buf.as_mut_ptr().add(12),
                                row_bytes * (dst_h as usize),
                            );
                        }
                    } else {
                        for row in 0..(dst_h as usize) {
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src_ptr.add(row * pitch),
                                    buf.as_mut_ptr().add(12 + row * row_bytes),
                                    row_bytes,
                                );
                            }
                        }
                    }
                    buf
                };
                let _ = &mut pkt;
                unsafe {
                    d3d_context.Unmap(stg_t, 0);
                }

                if is_window && eff_crop.is_none() && (frame_counter % 15 == 1 || probing_uncropped) {
                    let detected = detect_black_bars(&pkt[12..], dst_w, dst_h, out_is_nv12);
                    if let Some(d) = detected {
                        let similar = pending_crop.is_some_and(|p| {
                            (p.0 - d.0).abs() < 0.02
                                && (p.1 - d.1).abs() < 0.02
                                && (p.2 - d.2).abs() < 0.02
                                && (p.3 - d.3).abs() < 0.02
                        });
                        if similar {
                            pending_crop_hits = pending_crop_hits.saturating_add(1);
                        } else {
                            pending_crop = Some(d);
                            pending_crop_hits = 1;
                        }
                        if pending_crop_hits >= 2 || probing_uncropped {
                            active_crop = pending_crop;
                        }
                    } else {
                        pending_crop = None;
                        pending_crop_hits = 0;
                        active_crop = None;
                    }
                }

                if !probing_uncropped {
                    if last_keepalive_save.elapsed() >= Duration::from_millis(500) || last_pkt.is_none() {
                        last_pkt = Some(pkt.clone());
                        last_keepalive_save = Instant::now();
                    }
                    cfg.frames_sent.fetch_add(1, Ordering::Relaxed);
                    last_send = Instant::now();
                    if !sink.send_packet(pkt) {
                        break;
                    }
                }
            }
        } else if allow_send
            && last_send.elapsed()
                >= if fps >= 45 {
                    frame_interval.max(Duration::from_millis(33))
                } else {
                    Duration::from_millis(100)
                }
        {
            if let Some(pkt) = last_pkt.clone() {
                cfg.frames_sent.fetch_add(1, Ordering::Relaxed);
                last_send = Instant::now();
                if !sink.send_packet(pkt) {
                    break;
                }
            }
        }

        let elapsed = tick_start.elapsed();
        if elapsed < frame_interval {
            sleeper.sleep(frame_interval - elapsed);
        }
    }

    let _ = session.Close();
    let _ = frame_pool.Close();
    Ok(true)
}

#[cfg(target_os = "windows")]
fn run_gdi_fallback(
    source_id: &str,
    cfg: &CaptureConfig,
    sink: &FrameSink,
) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, HBITMAP, HDC,
        ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode, StretchBlt,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};

    let screen_idx = parse_screen_index(source_id);
    let window_hwnd = parse_window_hwnd(source_id).map(|v| HWND(v as *mut _));

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        let dst_dc = CreateCompatibleDC(Some(screen_dc));
        let mut dst_bmp: Option<HBITMAP> = None;
        let mut cur_dst_w = 0i32;
        let mut cur_dst_h = 0i32;
        let mut src_dc: Option<HDC> = None;
        let mut src_bmp: Option<HBITMAP> = None;
        let mut cur_src_w = 0i32;
        let mut cur_src_h = 0i32;

        while !cfg.stop.load(Ordering::Relaxed) {
            let tick_start = Instant::now();
            let max_w = cfg.max_width.load(Ordering::Relaxed);
            let max_h = cfg.max_height.load(Ordering::Relaxed);
            let fps = cfg.fps.load(Ordering::Relaxed).clamp(5, 60);
            let frame_interval = Duration::from_secs_f64(1.0 / (fps as f64));

            let mut captured_dims: Option<(i32, i32)> = None;
            if let Some(idx) = screen_idx {
                if let Some((_, x, y, src_w, src_h)) = resolve_monitor(idx) {
                    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, max_w, max_h);
                    if dst_bmp.is_none() || cur_dst_w != dst_w || cur_dst_h != dst_h {
                        if let Some(old) = dst_bmp.take() {
                            let _ = DeleteObject(old.into());
                        }
                        let bmp = CreateCompatibleBitmap(screen_dc, dst_w, dst_h);
                        SelectObject(dst_dc, bmp.into());
                        let _ = SetStretchBltMode(dst_dc, HALFTONE);
                        dst_bmp = Some(bmp);
                        cur_dst_w = dst_w;
                        cur_dst_h = dst_h;
                    }
                    let ok = if dst_w == src_w && dst_h == src_h {
                        BitBlt(dst_dc, 0, 0, dst_w, dst_h, Some(screen_dc), x, y, SRCCOPY).is_ok()
                    } else {
                        StretchBlt(
                            dst_dc, 0, 0, dst_w, dst_h, Some(screen_dc), x, y, src_w, src_h, SRCCOPY,
                        )
                        .as_bool()
                    };
                    if ok {
                        captured_dims = Some((dst_w, dst_h));
                    }
                }
            } else if let Some(hwnd) = window_hwnd {
                if !IsWindow(Some(hwnd)).as_bool() {
                    break;
                }
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    let src_w = rect.right - rect.left;
                    let src_h = rect.bottom - rect.top;
                    if src_w > 10 && src_h > 10 {
                        let (dst_w, dst_h) = fit_dimensions(src_w, src_h, max_w, max_h);
                        if src_dc.is_none() {
                            src_dc = Some(CreateCompatibleDC(Some(screen_dc)));
                        }
                        let sdc = src_dc.unwrap();
                        if src_bmp.is_none() || cur_src_w != src_w || cur_src_h != src_h {
                            if let Some(old) = src_bmp.take() {
                                let _ = DeleteObject(old.into());
                            }
                            let bmp = CreateCompatibleBitmap(screen_dc, src_w, src_h);
                            SelectObject(sdc, bmp.into());
                            src_bmp = Some(bmp);
                            cur_src_w = src_w;
                            cur_src_h = src_h;
                        }
                        if dst_bmp.is_none() || cur_dst_w != dst_w || cur_dst_h != dst_h {
                            if let Some(old) = dst_bmp.take() {
                                let _ = DeleteObject(old.into());
                            }
                            let bmp = CreateCompatibleBitmap(screen_dc, dst_w, dst_h);
                            SelectObject(dst_dc, bmp.into());
                            let _ = SetStretchBltMode(dst_dc, HALFTONE);
                            dst_bmp = Some(bmp);
                            cur_dst_w = dst_w;
                            cur_dst_h = dst_h;
                        }
                        let printed = PrintWindow(hwnd, sdc, PRINT_WINDOW_FLAGS(2)).as_bool()
                            || PrintWindow(hwnd, sdc, PRINT_WINDOW_FLAGS(0)).as_bool();
                        if printed {
                            let ok = if dst_w == src_w && dst_h == src_h {
                                BitBlt(dst_dc, 0, 0, dst_w, dst_h, Some(sdc), 0, 0, SRCCOPY).is_ok()
                            } else {
                                StretchBlt(
                                    dst_dc, 0, 0, dst_w, dst_h, Some(sdc), 0, 0, src_w, src_h, SRCCOPY,
                                )
                                .as_bool()
                            };
                            if ok {
                                captured_dims = Some((dst_w, dst_h));
                            }
                        }
                    }
                }
            } else {
                break;
            }

            if let (Some((dst_w, dst_h)), Some(bmp)) = (captured_dims, dst_bmp) {
                let mut bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: dst_w,
                        biHeight: -dst_h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let byte_len = (dst_w * dst_h * 4) as usize;
                let mut pkt = vec![0u8; 12 + byte_len];
                pkt[..4].copy_from_slice(&(dst_w as u32).to_le_bytes());
                pkt[4..8].copy_from_slice(&(dst_h as u32).to_le_bytes());
                pkt[8..12].copy_from_slice(&0u32.to_le_bytes());
                let lines = GetDIBits(
                    dst_dc,
                    bmp,
                    0,
                    dst_h as u32,
                    Some(pkt[12..].as_mut_ptr() as *mut _),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if lines > 0 && !sink.send_packet(pkt) {
                    break;
                }
            }

            let elapsed = tick_start.elapsed();
            if elapsed < frame_interval {
                std::thread::sleep(frame_interval - elapsed);
            }
        }

        if let Some(old) = dst_bmp {
            let _ = DeleteObject(old.into());
        }
        let _ = DeleteDC(dst_dc);
        if let Some(old) = src_bmp {
            let _ = DeleteObject(old.into());
        }
        if let Some(sdc) = src_dc {
            let _ = DeleteDC(sdc);
        }
        ReleaseDC(None, screen_dc);
    }
}

#[tauri::command]
pub fn start_screen_capture(
    state: tauri::State<'_, ScreenCaptureState>,
    source_id: String,
    max_width: Option<i32>,
    max_height: Option<i32>,
    fps: Option<u32>,
    on_frame: Channel<InvokeResponseBody>,
) -> StartScreenCaptureResult {
    let cfg = state.allocate_and_replace(
        max_width.unwrap_or(1280).clamp(320, 5120),
        max_height.unwrap_or(720).clamp(240, 2160),
        fps.unwrap_or(30).clamp(5, 120),
    );
    let session_id = cfg.session_id;
    let ws_stream = Arc::new(Mutex::new(None));
    let mut ws_port = 0u16;
    let ws_token = format!("ft_{}_{}", std::process::id(), session_id);

    if let Ok(listener) = TcpListener::bind("127.0.0.1:0") {
        if let Ok(addr) = listener.local_addr() {
            ws_port = addr.port();
            spawn_ws_accept_thread(
                listener,
                ws_token.clone(),
                cfg.stop.clone(),
                ws_stream.clone(),
            );
        }
    }

    let sink = FrameSink {
        ws_stream,
        channel: on_frame,
    };

    #[cfg(target_os = "windows")]
    std::thread::spawn(move || {
        let ran_wgc = match try_run_wgc_capture(&source_id, &cfg, &sink) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[FluxerTauriCapture] WGC error: {e:?}, falling back to GDI");
                false
            }
        };
        if !ran_wgc && !cfg.stop.load(Ordering::Relaxed) {
            eprintln!("[FluxerTauriCapture] Running GDI fallback for {source_id}");
            run_gdi_fallback(&source_id, &cfg, &sink);
        }
    });

    #[cfg(not(target_os = "windows"))]
    let _ = (source_id, sink);

    StartScreenCaptureResult {
        session_id,
        ws_port,
        ws_token,
    }
}

#[tauri::command]
pub fn update_screen_capture(
    state: tauri::State<'_, ScreenCaptureState>,
    session_id: Option<u64>,
    max_width: Option<i32>,
    max_height: Option<i32>,
    fps: Option<u32>,
) {
    state.update(session_id, max_width, max_height, fps);
}

#[tauri::command]
pub fn stop_screen_capture(
    state: tauri::State<'_, ScreenCaptureState>,
    session_id: Option<u64>,
) {
    state.stop_session(session_id);
}

#[tauri::command]
pub fn ack_screen_capture_frame(
    state: tauri::State<'_, ScreenCaptureState>,
    session_id: Option<u64>,
) {
    state.ack_frame(session_id);
}
