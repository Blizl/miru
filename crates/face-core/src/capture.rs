use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(feature = "test-camera")]
use std::path::PathBuf;
use std::ptr;

use thiserror::Error;

use crate::camera_pin::{self, PinError, PinnedDeviceInfo};
use crate::config::CameraConfig;
use crate::monotonic_ns;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_ANY: u32 = 0;

const V4L2_PIX_FMT_MJPEG: u32 = u32::from_le_bytes(*b"MJPG");
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");

const VIDIOC_S_FMT: c_ulong = 0xc0d0_5605;
const VIDIOC_REQBUFS: c_ulong = 0xc014_5608;
const VIDIOC_QUERYBUF: c_ulong = 0xc058_5609;
const VIDIOC_QBUF: c_ulong = 0xc058_560f;
const VIDIOC_DQBUF: c_ulong = 0xc058_5611;
const VIDIOC_STREAMON: c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: c_ulong = 0x4004_5613;
const VIDIOC_S_PARM: c_ulong = 0xc0cc_5616;

const TJPF_RGB: c_int = 0;
const TJFLAG_FASTDCT: c_int = 2048;

unsafe extern "C" {
    fn tjInitDecompress() -> *mut c_void;
    fn tjDestroy(handle: *mut c_void) -> c_int;
    fn tjDecompressHeader3(
        handle: *mut c_void,
        jpeg_buf: *const u8,
        jpeg_size: c_ulong,
        width: *mut c_int,
        height: *mut c_int,
        jpeg_subsamp: *mut c_int,
        jpeg_colorspace: *mut c_int,
    ) -> c_int;
    fn tjDecompress2(
        handle: *mut c_void,
        jpeg_buf: *const u8,
        jpeg_size: c_ulong,
        dst_buf: *mut u8,
        width: c_int,
        pitch: c_int,
        height: c_int,
        pixel_format: c_int,
        flags: c_int,
    ) -> c_int;
    fn tjGetErrorStr2(handle: *mut c_void) -> *const c_char;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    fmt: V4l2FormatUnion,
}

const _: () = assert!(std::mem::size_of::<V4l2Format>() == 208);

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

const _: () = assert!(std::mem::size_of::<V4l2RequestBuffers>() == 20);

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferM {
    offset: u32,
    userptr: c_ulong,
    planes: *mut c_void,
    fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    _pad0: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd_or_reserved: u32,
    _pad1: u32,
}

const _: () = assert!(std::mem::size_of::<V4l2Buffer>() == 88);

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2CaptureParm {
    capability: u32,
    capturemode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2ParmUnion {
    capture: V4l2CaptureParm,
    raw_data: [u8; 200],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2StreamParm {
    type_: u32,
    parm: V4l2ParmUnion,
}

const _: () = assert!(std::mem::size_of::<V4l2StreamParm>() == 204);

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("camera pin verification failed: {0}")]
    Pin(#[from] PinError),
    #[error("V4L2 ioctl {op} failed: {source}")]
    Ioctl {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("unsupported camera pixel format negotiated: 0x{0:08x}")]
    UnsupportedPixelFormat(u32),
    #[error("camera did not allocate any mmap buffers")]
    NoBuffersAllocated,
    #[error("mmap failed for V4L2 buffer {index}: {source}")]
    MmapFailed {
        index: u32,
        #[source]
        source: std::io::Error,
    },
    #[error("timed out waiting for camera frame after {0}ms")]
    Timeout(i32),
    #[error("camera stream ended")]
    EndOfStream,
    #[error("libturbojpeg error: {0}")]
    JpegDecode(String),
    #[error("camera session is already closed")]
    Closed,
    #[error("test-camera replay error: {0}")]
    Replay(String),
}

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_mono_ns: u64,
    pub sequence: u32,
}

impl CapturedFrame {
    /// Converts RGB24 buffer to BGR24 buffer.
    pub fn to_bgr(&self) -> Vec<u8> {
        let mut bgr = self.rgb.clone();
        for px in bgr.chunks_exact_mut(3) {
            px.swap(0, 2);
        }
        bgr
    }
}

struct MmapBuffer {
    ptr: *mut u8,
    length: usize,
}

// SAFETY: `MmapBuffer` owns a distinct kernel mmap region accessed exclusively via `&mut V4l2Camera`.
unsafe impl Send for MmapBuffer {}

impl Drop for MmapBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.length > 0 {
            // SAFETY: `self.ptr` and `self.length` were created by `libc::mmap` and are unmapped once.
            unsafe {
                libc::munmap(self.ptr as *mut c_void, self.length);
            }
            self.ptr = ptr::null_mut();
            self.length = 0;
        }
    }
}

struct TurboJpegDecompressor {
    handle: *mut c_void,
}

// SAFETY: `tjhandle` is used exclusively by `&mut V4l2Camera` on a single owning thread at a time.
unsafe impl Send for TurboJpegDecompressor {}

impl TurboJpegDecompressor {
    fn new() -> Result<Self, CaptureError> {
        // SAFETY: libturbojpeg initialization takes no pointers.
        let handle = unsafe { tjInitDecompress() };
        if handle.is_null() {
            return Err(CaptureError::JpegDecode(
                "tjInitDecompress returned NULL".to_string(),
            ));
        }
        Ok(Self { handle })
    }

    fn last_error(&self) -> String {
        // SAFETY: `self.handle` is valid.
        let ptr = unsafe { tjGetErrorStr2(self.handle) };
        if ptr.is_null() {
            "unknown turbojpeg error".to_string()
        } else {
            // SAFETY: `tjGetErrorStr2` returns a static or handle-owned NUL-terminated string.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }

    fn decode_rgb(&mut self, jpeg: &[u8]) -> Result<(Vec<u8>, u32, u32), CaptureError> {
        if jpeg.is_empty() {
            return Err(CaptureError::JpegDecode("empty MJPG buffer".to_string()));
        }
        let mut width: c_int = 0;
        let mut height: c_int = 0;
        let mut subsamp: c_int = 0;
        let mut colorspace: c_int = 0;
        // SAFETY: valid pointers and slice bounds.
        let rc = unsafe {
            tjDecompressHeader3(
                self.handle,
                jpeg.as_ptr(),
                jpeg.len() as c_ulong,
                &mut width,
                &mut height,
                &mut subsamp,
                &mut colorspace,
            )
        };
        if rc != 0 || width <= 0 || height <= 0 {
            return Err(CaptureError::JpegDecode(self.last_error()));
        }
        let w = width as usize;
        let h = height as usize;
        let mut out = vec![0u8; w * h * 3];
        // SAFETY: `out` has exact size `w * h * 3`.
        let rc2 = unsafe {
            tjDecompress2(
                self.handle,
                jpeg.as_ptr(),
                jpeg.len() as c_ulong,
                out.as_mut_ptr(),
                width,
                0,
                height,
                TJPF_RGB,
                TJFLAG_FASTDCT,
            )
        };
        if rc2 != 0 {
            return Err(CaptureError::JpegDecode(self.last_error()));
        }
        Ok((out, width as u32, height as u32))
    }
}

impl Drop for TurboJpegDecompressor {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was allocated by `tjInitDecompress`.
            unsafe {
                tjDestroy(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

fn xioctl<T>(fd: i32, req: c_ulong, arg: *mut T, op: &'static str) -> Result<(), CaptureError> {
    loop {
        // SAFETY: caller provides a valid kernel struct pointer for `req`.
        let rc = unsafe { libc::ioctl(fd, req as _, arg) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(CaptureError::Ioctl { op, source: err });
    }
}

fn yuyv_to_rgb24(yuyv: &[u8], width: u32, height: u32) -> Vec<u8> {
    let total_px = (width as usize) * (height as usize);
    let mut rgb = vec![0u8; total_px * 3];
    let pairs = total_px / 2;
    for i in 0..pairs {
        let src_idx = i * 4;
        if src_idx + 3 >= yuyv.len() {
            break;
        }
        let y0 = yuyv[src_idx] as i32;
        let u = yuyv[src_idx + 1] as i32 - 128;
        let y1 = yuyv[src_idx + 2] as i32;
        let v = yuyv[src_idx + 3] as i32 - 128;

        let c0 = y0 - 16;
        let c1 = y1 - 16;
        let r_add = 409 * v + 128;
        let g_add = -100 * u - 208 * v + 128;
        let b_add = 516 * u + 128;

        let dst0 = i * 6;
        rgb[dst0] = ((298 * c0 + r_add) >> 8).clamp(0, 255) as u8;
        rgb[dst0 + 1] = ((298 * c0 + g_add) >> 8).clamp(0, 255) as u8;
        rgb[dst0 + 2] = ((298 * c0 + b_add) >> 8).clamp(0, 255) as u8;

        rgb[dst0 + 3] = ((298 * c1 + r_add) >> 8).clamp(0, 255) as u8;
        rgb[dst0 + 4] = ((298 * c1 + g_add) >> 8).clamp(0, 255) as u8;
        rgb[dst0 + 5] = ((298 * c1 + b_add) >> 8).clamp(0, 255) as u8;
    }
    rgb
}

pub struct V4l2Camera {
    fd: Option<OwnedFd>,
    pub pin_info: PinnedDeviceInfo,
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    buffers: Vec<MmapBuffer>,
    streaming: bool,
    tj: TurboJpegDecompressor,
}

impl V4l2Camera {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        let (fd, pin_info) = camera_pin::open_pinned_device(config)?;
        let raw_fd = fd.as_raw_fd();

        // Try MJPG first, fall back to YUYV.
        let mut negotiated_fmt = None;
        for &pixfmt in &[V4L2_PIX_FMT_MJPEG, V4L2_PIX_FMT_YUYV] {
            // SAFETY: zeroed union + valid fields.
            let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
            fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            fmt.fmt.pix = V4l2PixFormat {
                width: config.width,
                height: config.height,
                pixelformat: pixfmt,
                field: V4L2_FIELD_ANY,
                bytesperline: 0,
                sizeimage: 0,
                colorspace: 0,
                priv_: 0,
                flags: 0,
                ycbcr_enc: 0,
                quantization: 0,
                xfer_func: 0,
            };
            if xioctl(raw_fd, VIDIOC_S_FMT, &mut fmt, "VIDIOC_S_FMT").is_ok() {
                // SAFETY: `pix` is the active union field for capture.
                let pix = unsafe { fmt.fmt.pix };
                if pix.pixelformat == V4L2_PIX_FMT_MJPEG || pix.pixelformat == V4L2_PIX_FMT_YUYV {
                    negotiated_fmt = Some(pix);
                    break;
                }
            }
        }

        let pix = negotiated_fmt.ok_or(CaptureError::UnsupportedPixelFormat(0))?;

        // Best-effort FPS configuration (some cameras ignore S_PARM).
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        parm.parm.capture.timeperframe = V4l2Fract {
            numerator: 1,
            denominator: config.fps.max(1),
        };
        let _ = xioctl(raw_fd, VIDIOC_S_PARM, &mut parm, "VIDIOC_S_PARM");

        // Request 4 mmap ring buffers.
        let mut req = V4l2RequestBuffers {
            count: 4,
            type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        xioctl(raw_fd, VIDIOC_REQBUFS, &mut req, "VIDIOC_REQBUFS")?;
        if req.count == 0 {
            return Err(CaptureError::NoBuffersAllocated);
        }

        let mut buffers: Vec<MmapBuffer> = Vec::with_capacity(req.count as usize);
        for idx in 0..req.count {
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            buf.index = idx;
            xioctl(raw_fd, VIDIOC_QUERYBUF, &mut buf, "VIDIOC_QUERYBUF")?;

            let offset = unsafe { buf.m.offset };
            let length = buf.length as usize;
            // SAFETY: kernel-provided V4L2 mmap offset & length.
            let ptr = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    raw_fd,
                    offset as libc::off_t,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error();
                return Err(CaptureError::MmapFailed {
                    index: idx,
                    source: err,
                });
            }
            buffers.push(MmapBuffer {
                ptr: ptr as *mut u8,
                length,
            });
        }

        let mut cam = Self {
            fd: Some(fd),
            pin_info,
            width: pix.width,
            height: pix.height,
            pixelformat: pix.pixelformat,
            buffers,
            streaming: false,
            tj: TurboJpegDecompressor::new()?,
        };

        for idx in 0..cam.buffers.len() as u32 {
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            buf.index = idx;
            xioctl(raw_fd, VIDIOC_QBUF, &mut buf, "VIDIOC_QBUF")?;
        }

        let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        xioctl(raw_fd, VIDIOC_STREAMON, &mut buf_type, "VIDIOC_STREAMON")?;
        cam.streaming = true;
        Ok(cam)
    }

    fn poll_readable(&self, timeout_ms: i32) -> Result<bool, CaptureError> {
        let fd = self.fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: valid `pollfd` pointer.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc > 0 {
                return Ok((pfd.revents & libc::POLLIN) != 0);
            }
            if rc == 0 {
                return Ok(false);
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(CaptureError::Ioctl {
                op: "poll",
                source: err,
            });
        }
    }

    /// Drains any already-queued stale frames from the V4L2 ring buffer so the next read is fresh.
    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        let raw_fd = self.fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
        let mut drained = 0usize;
        for _ in 0..16 {
            if !self.poll_readable(0)? {
                break;
            }
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            xioctl(raw_fd, VIDIOC_DQBUF, &mut buf, "VIDIOC_DQBUF")?;
            xioctl(raw_fd, VIDIOC_QBUF, &mut buf, "VIDIOC_QBUF")?;
            drained += 1;
        }
        Ok(drained)
    }

    /// Reads the next frame from the stream, returning decoded RGB24 and `CLOCK_MONOTONIC` timestamp.
    pub fn next_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        self.dequeue_and_decode(timeout_ms, false).map(|(f, _)| f)
    }

    /// Reads the newest frame currently ready in the V4L2 ring buffer, skipping (without
    /// JPEG decoding) any older frames that piled up while previous inference ran.
    /// Returns `(frame, stale_dropped)`.
    pub fn next_latest_frame_counted(
        &mut self,
        timeout_ms: i32,
    ) -> Result<(CapturedFrame, usize), CaptureError> {
        self.dequeue_and_decode(timeout_ms, true)
    }

    fn dequeue_and_decode(
        &mut self,
        timeout_ms: i32,
        drop_stale: bool,
    ) -> Result<(CapturedFrame, usize), CaptureError> {
        let raw_fd = self.fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
        if !self.poll_readable(timeout_ms)? {
            return Err(CaptureError::Timeout(timeout_ms));
        }

        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        xioctl(raw_fd, VIDIOC_DQBUF, &mut buf, "VIDIOC_DQBUF")?;

        let mut stale_dropped = 0usize;
        if drop_stale {
            for _ in 0..16 {
                if !self.poll_readable(0)? {
                    break;
                }
                // A newer frame is already ready in the V4L2 ring buffer; re-queue the
                // superseded buffer without JPEG decoding and advance to the newest one.
                xioctl(raw_fd, VIDIOC_QBUF, &mut buf, "VIDIOC_QBUF")?;
                buf = unsafe { std::mem::zeroed() };
                buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
                buf.memory = V4L2_MEMORY_MMAP;
                xioctl(raw_fd, VIDIOC_DQBUF, &mut buf, "VIDIOC_DQBUF")?;
                stale_dropped += 1;
            }
        }

        let ts_ns = monotonic_ns();
        let seq = buf.sequence;
        let idx = buf.index as usize;
        let bytesused = buf.bytesused as usize;

        let decode_res = if idx < self.buffers.len() {
            let cap_len = bytesused.min(self.buffers[idx].length);
            // SAFETY: `idx` is within mapped buffers and `cap_len <= length`.
            let slice = unsafe { std::slice::from_raw_parts(self.buffers[idx].ptr, cap_len) };
            match self.pixelformat {
                V4L2_PIX_FMT_MJPEG => self.tj.decode_rgb(slice),
                V4L2_PIX_FMT_YUYV => {
                    Ok((yuyv_to_rgb24(slice, self.width, self.height), self.width, self.height))
                }
                other => Err(CaptureError::UnsupportedPixelFormat(other)),
            }
        } else {
            Err(CaptureError::Replay(format!("invalid V4L2 buffer index {idx}")))
        };

        // Always re-queue buffer before propagating decode errors.
        let q_res = xioctl(raw_fd, VIDIOC_QBUF, &mut buf, "VIDIOC_QBUF");
        let (rgb, width, height) = decode_res?;
        q_res?;

        Ok((
            CapturedFrame {
                rgb,
                width,
                height,
                timestamp_mono_ns: ts_ns,
                sequence: seq,
            },
            stale_dropped,
        ))
    }

    /// Synchronously executes `VIDIOC_STREAMOFF`, unmaps buffers, and closes the fd (LED off).
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if let Some(fd) = self.fd.take() {
            if self.streaming {
                let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
                let _ = xioctl(
                    fd.as_raw_fd(),
                    VIDIOC_STREAMOFF,
                    &mut buf_type,
                    "VIDIOC_STREAMOFF",
                );
                self.streaming = false;
            }
            self.buffers.clear();
            drop(fd);
        }
    }
}

impl Drop for V4l2Camera {
    fn drop(&mut self) {
        self.close_inner();
    }
}

#[cfg(feature = "test-camera")]
mod replay {
    use super::*;
    use serde::Deserialize;
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    #[derive(Debug, Deserialize, Default)]
    struct ReplayManifest {
        #[serde(default)]
        is_v4l2loopback: bool,
        #[serde(default)]
        driver: Option<String>,
        #[serde(default)]
        vendor_id: Option<String>,
        #[serde(default)]
        product_id: Option<String>,
        #[serde(default)]
        serial: Option<String>,
        #[serde(default)]
        frames: Vec<String>,
        #[serde(default)]
        timestamps_ms: Vec<u64>,
        #[serde(default)]
        frame_interval_ms: Option<u64>,
        #[serde(default)]
        pace_realtime: bool,
        #[serde(default)]
        mock_sysfs: Option<String>,
    }

    pub struct ReplayCamera {
        frame_paths: Vec<PathBuf>,
        timestamps_ms: Vec<u64>,
        frame_interval_ms: Option<u64>,
        pace_realtime: bool,
        open_mono_ns: u64,
        cursor: usize,
        closed: bool,
        pub pin_info: PinnedDeviceInfo,
    }

    impl ReplayCamera {
        pub fn open(config: &CameraConfig, seq_dir: &Path) -> Result<Self, CaptureError> {
            if !seq_dir.is_dir() {
                return Err(CaptureError::Replay(format!(
                    "test_sequence_dir {} does not exist",
                    seq_dir.display()
                )));
            }

            let manifest_path = seq_dir.join("manifest.json");
            let manifest: ReplayManifest = if manifest_path.is_file() {
                let raw = fs::read_to_string(&manifest_path)
                    .map_err(|e| CaptureError::Replay(format!("read manifest.json: {e}")))?;
                serde_json::from_str(&raw)
                    .map_err(|e| CaptureError::Replay(format!("parse manifest.json: {e}")))?
            } else {
                ReplayManifest::default()
            };

            let dev_label = config
                .device
                .as_deref()
                .unwrap_or("/dev/video0")
                .to_string();
            let dev_name = Path::new(&dev_label)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("video0");

            if config.reject_v4l2loopback
                && (manifest.is_v4l2loopback
                    || manifest
                        .driver
                        .as_deref()
                        .is_some_and(camera_pin::is_loopback_name))
            {
                return Err(CaptureError::Pin(PinError::V4l2LoopbackRejected {
                    device: dev_label,
                    driver: manifest
                        .driver
                        .unwrap_or_else(|| "v4l2loopback".to_string()),
                }));
            }

            let mock_sysfs = config.mock_sysfs_dir.clone().or_else(|| {
                manifest.mock_sysfs.as_deref().map(|rel| {
                    let p = PathBuf::from(rel);
                    if p.is_absolute() {
                        p
                    } else {
                        seq_dir.join(p)
                    }
                })
            });

            let mut pin_info = PinnedDeviceInfo {
                device_path: PathBuf::from(&dev_label),
                driver: manifest
                    .driver
                    .clone()
                    .unwrap_or_else(|| "uvcvideo".to_string()),
                card: "Replay Test Camera".to_string(),
                bus_info: "usb-replay".to_string(),
                vendor_id: config.vendor_id.clone(),
                product_id: config.product_id.clone(),
                serial: config.serial.clone(),
                capabilities: camera_pin::V4L2_CAP_VIDEO_CAPTURE | camera_pin::V4L2_CAP_STREAMING,
            };

            if let Some(sysfs_root) = mock_sysfs {
                let sys_info = camera_pin::verify_sysfs_pin(
                    dev_name,
                    &config.vendor_id,
                    &config.product_id,
                    config.serial.as_deref(),
                    config.reject_v4l2loopback,
                    &sysfs_root,
                )?;
                pin_info.driver = sys_info.driver;
                pin_info.vendor_id = sys_info.vendor_id;
                pin_info.product_id = sys_info.product_id;
                pin_info.serial = sys_info.serial;
            } else if let (Some(vid), Some(pid)) = (&manifest.vendor_id, &manifest.product_id) {
                if !vid.eq_ignore_ascii_case(&config.vendor_id)
                    || !pid.eq_ignore_ascii_case(&config.product_id)
                {
                    return Err(CaptureError::Pin(PinError::UsbMismatch {
                        device: dev_label,
                        got_vid: vid.clone(),
                        got_pid: pid.clone(),
                        exp_vid: config.vendor_id.clone(),
                        exp_pid: config.product_id.clone(),
                    }));
                }
                if let Some(exp_ser) = config.serial.as_deref().filter(|s| !s.is_empty())
                    && manifest.serial.as_deref() != Some(exp_ser)
                {
                    return Err(CaptureError::Pin(PinError::SerialMismatch {
                        device: dev_label,
                        got: manifest.serial.clone(),
                        expected: exp_ser.to_string(),
                    }));
                }
            }

            let frame_paths: Vec<PathBuf> = if !manifest.frames.is_empty() {
                manifest.frames.iter().map(|f| seq_dir.join(f)).collect()
            } else {
                let mut paths: Vec<PathBuf> = fs::read_dir(seq_dir)
                    .map_err(|e| CaptureError::Replay(format!("read_dir: {e}")))?
                    .filter_map(|e| e.ok().map(|x| x.path()))
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|ext| {
                                    matches!(
                                        ext.to_ascii_lowercase().as_str(),
                                        "png" | "jpg" | "jpeg"
                                    )
                                })
                    })
                    .collect();
                paths.sort();
                paths
            };

            if frame_paths.is_empty() {
                return Err(CaptureError::Replay(format!(
                    "no image frames found in {}",
                    seq_dir.display()
                )));
            }

            for p in &frame_paths {
                if !p.is_file() {
                    return Err(CaptureError::Replay(format!(
                        "replay frame {} does not exist",
                        p.display()
                    )));
                }
            }

            Ok(Self {
                frame_paths,
                timestamps_ms: manifest.timestamps_ms,
                frame_interval_ms: manifest.frame_interval_ms,
                pace_realtime: manifest.pace_realtime,
                open_mono_ns: monotonic_ns(),
                cursor: 0,
                closed: false,
                pin_info,
            })
        }

        pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
            if self.closed {
                return Err(CaptureError::Closed);
            }
            Ok(0)
        }

        pub fn next_frame(&mut self, _timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
            if self.closed {
                return Err(CaptureError::Closed);
            }
            if self.cursor >= self.frame_paths.len() {
                return Err(CaptureError::EndOfStream);
            }
            let idx = self.cursor;
            self.cursor += 1;

            if let Some(interval_ms) = self.frame_interval_ms
                && self.timestamps_ms.get(idx).is_none()
                && interval_ms > 0
                && idx > 0
            {
                std::thread::sleep(Duration::from_millis(interval_ms));
            }

            let p = &self.frame_paths[idx];
            let img = image::open(p).map_err(|e| {
                CaptureError::Replay(format!("failed to decode {}: {e}", p.display()))
            })?;
            let rgb_img = img.to_rgb8();
            let (w, h) = rgb_img.dimensions();

            let timestamp_mono_ns = if let Some(&ts_ms) = self.timestamps_ms.get(idx) {
                let target_ns = self.open_mono_ns.saturating_add(ts_ms * 1_000_000);
                if self.pace_realtime {
                    let now = monotonic_ns();
                    if target_ns > now {
                        std::thread::sleep(Duration::from_nanos(target_ns - now));
                    }
                    monotonic_ns()
                } else {
                    target_ns
                }
            } else {
                monotonic_ns()
            };

            Ok(CapturedFrame {
                rgb: rgb_img.into_raw(),
                width: w,
                height: h,
                timestamp_mono_ns,
                sequence: idx as u32,
            })
        }

        pub fn close(mut self) {
            self.closed = true;
        }
    }
}

#[cfg(feature = "test-camera")]
pub use replay::ReplayCamera;

/// Unified camera session supporting live V4L2 hardware and `#[cfg(feature = "test-camera")]` replay.
pub enum CameraSession {
    V4l2(V4l2Camera),
    #[cfg(feature = "test-camera")]
    Replay(ReplayCamera),
}

impl CameraSession {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        #[cfg(feature = "test-camera")]
        if let Some(seq_dir) = config.test_sequence_dir.as_deref() {
            return Ok(Self::Replay(ReplayCamera::open(config, seq_dir)?));
        }
        Ok(Self::V4l2(V4l2Camera::open(config)?))
    }

    pub fn pin_info(&self) -> &PinnedDeviceInfo {
        match self {
            Self::V4l2(c) => &c.pin_info,
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => &c.pin_info,
        }
    }

    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        match self {
            Self::V4l2(c) => c.drain_stale(),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.drain_stale(),
        }
    }

    pub fn next_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        match self {
            Self::V4l2(c) => c.next_frame(timeout_ms),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.next_frame(timeout_ms),
        }
    }

    /// Reads the newest ready frame from the camera without blocking on an extra frame
    /// interval when one is already queued, skipping older buffered frames without decoding.
    /// Returns `(frame, stale_dropped)`. Replay cameras remain deterministic (`stale_dropped = 0`).
    pub fn next_latest_frame_counted(
        &mut self,
        timeout_ms: i32,
    ) -> Result<(CapturedFrame, usize), CaptureError> {
        match self {
            Self::V4l2(c) => c.next_latest_frame_counted(timeout_ms),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.next_frame(timeout_ms).map(|f| (f, 0)),
        }
    }

    pub fn next_latest_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        self.next_latest_frame_counted(timeout_ms).map(|(f, _)| f)
    }

    pub fn next_fresh_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        let _ = self.drain_stale()?;
        self.next_frame(timeout_ms)
    }

    pub fn close(self) {
        match self {
            Self::V4l2(c) => c.close(),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.close(),
        }
    }
}
