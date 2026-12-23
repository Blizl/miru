use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::camera_pin::{
    self, PinError, PinnedDeviceInfo, V4L2_CAP_STREAMING, V4L2_CAP_VIDEO_CAPTURE,
    V4L2_CAP_VIDEO_CAPTURE_MPLANE,
};
use crate::config::{CameraBackend, CameraConfig, CameraModality, CameraPinMode};
use crate::monotonic_ns;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE: u32 = 9;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_ANY: u32 = 0;
const VIDEO_MAX_PLANES: usize = 8;

pub const V4L2_PIX_FMT_MJPEG: u32 = u32::from_le_bytes(*b"MJPG");
pub const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
pub const V4L2_PIX_FMT_UYVY: u32 = u32::from_le_bytes(*b"UYVY");
pub const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const V4L2_PIX_FMT_NV12M: u32 = u32::from_le_bytes(*b"NM12");
pub const V4L2_PIX_FMT_NV21: u32 = u32::from_le_bytes(*b"NV21");
pub const V4L2_PIX_FMT_NV21M: u32 = u32::from_le_bytes(*b"NM21");
pub const V4L2_PIX_FMT_YU12: u32 = u32::from_le_bytes(*b"YU12");
pub const V4L2_PIX_FMT_YU12M: u32 = u32::from_le_bytes(*b"YM12");
pub const V4L2_PIX_FMT_RGB24: u32 = u32::from_le_bytes(*b"RGB3");
pub const V4L2_PIX_FMT_BGR24: u32 = u32::from_le_bytes(*b"BGR3");
pub const V4L2_PIX_FMT_GREY: u32 = u32::from_le_bytes(*b"GREY");
pub const V4L2_PIX_FMT_Y16: u32 = u32::from_le_bytes(*b"Y16 ");
pub const V4L2_PIX_FMT_Y10: u32 = u32::from_le_bytes(*b"Y10 ");
pub const V4L2_PIX_FMT_Y12: u32 = u32::from_le_bytes(*b"Y12 ");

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
#[derive(Clone, Copy, Default)]
struct V4l2PlanePixFormat {
    sizeimage: u32,
    bytesperline: u32,
    reserved: [u16; 6],
}

const _: () = assert!(std::mem::size_of::<V4l2PlanePixFormat>() == 20);

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormatMplane {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    colorspace: u32,
    plane_fmt: [V4l2PlanePixFormat; VIDEO_MAX_PLANES],
    num_planes: u8,
    flags: u8,
    ycbcr_enc: u8,
    quantization: u8,
    xfer_func: u8,
    reserved: [u8; 7],
}

const _: () = assert!(std::mem::size_of::<V4l2PixFormatMplane>() == 192);

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    pix_mp: V4l2PixFormatMplane,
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
union V4l2PlaneM {
    mem_offset: u32,
    userptr: c_ulong,
    fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Plane {
    bytesused: u32,
    length: u32,
    m: V4l2PlaneM,
    data_offset: u32,
    reserved: [u32; 11],
}

const _: () = assert!(std::mem::size_of::<V4l2Plane>() == 64);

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
    #[error("camera backend error ({backend}): {message}")]
    Backend {
        backend: &'static str,
        message: String,
    },
    #[error("camera session is already closed")]
    Closed,
    #[error("test-camera replay error: {0}")]
    Replay(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameModality {
    #[default]
    Rgb,
    IrGray8,
    IrGray16,
}

impl FrameModality {
    pub fn is_ir(self) -> bool {
        matches!(self, Self::IrGray8 | Self::IrGray16)
    }

    pub fn as_str(self) -> &'static str {
        if self.is_ir() { "ir" } else { "rgb" }
    }
}

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_mono_ns: u64,
    pub sequence: u32,
    pub modality: FrameModality,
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

struct V4l2MappedBuffer {
    planes: Vec<MmapBuffer>,
    qbuf_planes: Box<[V4l2Plane; VIDEO_MAX_PLANES]>,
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

#[inline(always)]
fn yuv_to_rgb_pixel(y: i32, u: i32, v: i32) -> [u8; 3] {
    let c = y - 16;
    let d = u - 128;
    let e = v - 128;
    let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
    let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
    let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
    [r, g, b]
}

pub fn yuyv_to_rgb24_strided(yuyv: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (stride as usize).max(w * 2);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let src_row_start = row * row_stride;
        let dst_row_start = row * w * 3;
        let pairs = w / 2;
        for pair in 0..pairs {
            let s = src_row_start + pair * 4;
            if s + 3 >= yuyv.len() {
                break;
            }
            let y0 = yuyv[s] as i32;
            let u = yuyv[s + 1] as i32;
            let y1 = yuyv[s + 2] as i32;
            let v = yuyv[s + 3] as i32;
            let d = dst_row_start + pair * 6;
            let p0 = yuv_to_rgb_pixel(y0, u, v);
            let p1 = yuv_to_rgb_pixel(y1, u, v);
            rgb[d..d + 3].copy_from_slice(&p0);
            rgb[d + 3..d + 6].copy_from_slice(&p1);
        }
    }
    rgb
}

pub fn yuyv_to_rgb24(yuyv: &[u8], width: u32, height: u32) -> Vec<u8> {
    yuyv_to_rgb24_strided(yuyv, width, height, width * 2)
}

pub fn uyvy_to_rgb24(uyvy: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (stride as usize).max(w * 2);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let src_row_start = row * row_stride;
        let dst_row_start = row * w * 3;
        let pairs = w / 2;
        for pair in 0..pairs {
            let s = src_row_start + pair * 4;
            if s + 3 >= uyvy.len() {
                break;
            }
            let u = uyvy[s] as i32;
            let y0 = uyvy[s + 1] as i32;
            let v = uyvy[s + 2] as i32;
            let y1 = uyvy[s + 3] as i32;
            let d = dst_row_start + pair * 6;
            let p0 = yuv_to_rgb_pixel(y0, u, v);
            let p1 = yuv_to_rgb_pixel(y1, u, v);
            rgb[d..d + 3].copy_from_slice(&p0);
            rgb[d + 3..d + 6].copy_from_slice(&p1);
        }
    }
    rgb
}

pub fn nv12_to_rgb24(
    y_plane: &[u8],
    uv_plane: &[u8],
    width: u32,
    height: u32,
    y_stride: u32,
    uv_stride: u32,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let ys = (y_stride as usize).max(w);
    let uvs = (uv_stride as usize).max(w);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let y_row = row * ys;
        let uv_row = (row / 2) * uvs;
        let dst_row = row * w * 3;
        for col in 0..w {
            let y_idx = y_row + col;
            let uv_idx = uv_row + (col / 2) * 2;
            let y = y_plane.get(y_idx).copied().unwrap_or(16) as i32;
            let u = uv_plane.get(uv_idx).copied().unwrap_or(128) as i32;
            let v = uv_plane.get(uv_idx + 1).copied().unwrap_or(128) as i32;
            let px = yuv_to_rgb_pixel(y, u, v);
            let d = dst_row + col * 3;
            rgb[d..d + 3].copy_from_slice(&px);
        }
    }
    rgb
}

pub fn nv21_to_rgb24(
    y_plane: &[u8],
    vu_plane: &[u8],
    width: u32,
    height: u32,
    y_stride: u32,
    vu_stride: u32,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let ys = (y_stride as usize).max(w);
    let vus = (vu_stride as usize).max(w);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let y_row = row * ys;
        let vu_row = (row / 2) * vus;
        let dst_row = row * w * 3;
        for col in 0..w {
            let y_idx = y_row + col;
            let vu_idx = vu_row + (col / 2) * 2;
            let y = y_plane.get(y_idx).copied().unwrap_or(16) as i32;
            let v = vu_plane.get(vu_idx).copied().unwrap_or(128) as i32;
            let u = vu_plane.get(vu_idx + 1).copied().unwrap_or(128) as i32;
            let px = yuv_to_rgb_pixel(y, u, v);
            let d = dst_row + col * 3;
            rgb[d..d + 3].copy_from_slice(&px);
        }
    }
    rgb
}

#[allow(clippy::too_many_arguments)]
pub fn yu12_to_rgb24(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    width: u32,
    height: u32,
    y_stride: u32,
    u_stride: u32,
    v_stride: u32,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let ys = (y_stride as usize).max(w);
    let us = (u_stride as usize).max(w.div_ceil(2));
    let vs = (v_stride as usize).max(w.div_ceil(2));
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let y_row = row * ys;
        let u_row = (row / 2) * us;
        let v_row = (row / 2) * vs;
        let dst_row = row * w * 3;
        for col in 0..w {
            let y = y_plane.get(y_row + col).copied().unwrap_or(16) as i32;
            let u = u_plane.get(u_row + col / 2).copied().unwrap_or(128) as i32;
            let v = v_plane.get(v_row + col / 2).copied().unwrap_or(128) as i32;
            let px = yuv_to_rgb_pixel(y, u, v);
            let d = dst_row + col * 3;
            rgb[d..d + 3].copy_from_slice(&px);
        }
    }
    rgb
}

pub fn bgr24_to_rgb24(bgr: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (stride as usize).max(w * 3);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let src_row = row * row_stride;
        let dst_row = row * w * 3;
        for col in 0..w {
            let s = src_row + col * 3;
            if s + 2 >= bgr.len() {
                break;
            }
            let d = dst_row + col * 3;
            rgb[d] = bgr[s + 2];
            rgb[d + 1] = bgr[s + 1];
            rgb[d + 2] = bgr[s];
        }
    }
    rgb
}

pub fn rgb24_to_rgb24(src: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (stride as usize).max(w * 3);
    if row_stride == w * 3 && src.len() >= w * h * 3 {
        return src[..w * h * 3].to_vec();
    }
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let src_row = row * row_stride;
        let dst_row = row * w * 3;
        let avail = src.len().saturating_sub(src_row).min(w * 3);
        if avail > 0 {
            rgb[dst_row..dst_row + avail].copy_from_slice(&src[src_row..src_row + avail]);
        }
    }
    rgb
}

pub fn grey8_to_rgb24(grey: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (stride as usize).max(w);
    let mut rgb = vec![0u8; w * h * 3];
    for row in 0..h {
        let src_row = row * row_stride;
        let dst_row = row * w * 3;
        for col in 0..w {
            let s = src_row + col;
            if s >= grey.len() {
                break;
            }
            let v = grey[s];
            let d = dst_row + col * 3;
            rgb[d] = v;
            rgb[d + 1] = v;
            rgb[d + 2] = v;
        }
    }
    rgb
}

/// Converts 16-bit little-endian monochrome IR frames (`Y16`, `Y10`, `Y12`, `R16`, `R10`, `R12`)
/// into RGB24 with adaptive dynamic-range stretching (1%–99% percentile stretch over the detected
/// 10-bit / 12-bit / 16-bit sensor range), safely clamped so pitch-black emitter-off frames are
/// never amplified into false bright noise.
pub fn y16_to_rgb24_adaptive(src: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let total_pixels = w.saturating_mul(h);
    let mut rgb = vec![0u8; total_pixels.saturating_mul(3)];
    if total_pixels == 0 {
        return rgb;
    }
    let row_stride = (stride as usize).max(w * 2);

    // Pass 1: find maximum raw sample to infer effective bit-depth ceiling (10 / 12 / 16-bit).
    let mut max_val: u16 = 0;
    let mut valid_pixels: usize = 0;
    for row in 0..h {
        let src_row = row * row_stride;
        for col in 0..w {
            let s = src_row + col * 2;
            if s + 1 >= src.len() {
                break;
            }
            let v = u16::from_le_bytes([src[s], src[s + 1]]);
            if v > max_val {
                max_val = v;
            }
            valid_pixels += 1;
        }
    }
    if max_val == 0 || valid_pixels == 0 {
        return rgb;
    }

    let bit_ceil: u32 = if max_val <= 1023 {
        1023
    } else if max_val <= 4095 {
        4095
    } else {
        65535
    };

    // Pass 2: 1024-bin histogram for O(N) 1%–99% percentile estimation.
    const BINS: usize = 1024;
    let mut hist = [0u32; BINS];
    for row in 0..h {
        let src_row = row * row_stride;
        for col in 0..w {
            let s = src_row + col * 2;
            if s + 1 >= src.len() {
                break;
            }
            let v = u16::from_le_bytes([src[s], src[s + 1]]) as u32;
            let bin = ((v * (BINS as u32 - 1)) / bit_ceil).min((BINS - 1) as u32) as usize;
            hist[bin] = hist[bin].saturating_add(1);
        }
    }

    let target_lo = (valid_pixels / 100) as u32;
    let target_hi = ((valid_pixels * 99) / 100).max(1) as u32;
    let mut cum = 0u32;
    let mut b01 = 0usize;
    let mut b99 = BINS - 1;
    let mut found_lo = false;
    for (idx, &cnt) in hist.iter().enumerate() {
        cum = cum.saturating_add(cnt);
        if !found_lo && cum > target_lo {
            b01 = idx;
            found_lo = true;
        }
        if cum >= target_hi {
            b99 = idx;
            break;
        }
    }

    let lo = (b01 as u32 * bit_ceil) / (BINS as u32 - 1);
    let hi = ((b99 as u32 * bit_ceil) / (BINS as u32 - 1)).max(lo);

    // Guard against amplifying pitch-black emitter-off sensor noise or flat uniform frames.
    // Use the 99th-percentile `hi` (not single-pixel `max_val`) so a few hot sensor pixels
    // on a dark strobe-off Y16 frame never trigger full-range noise stretching.
    let min_signal = (bit_ceil / 16).max(1);
    let min_span = (bit_ceil / 64).max(1);
    let use_stretch = hi >= min_signal && hi.saturating_sub(lo) >= min_span;
    let span = hi.saturating_sub(lo).max(1);

    for row in 0..h {
        let src_row = row * row_stride;
        let dst_row = row * w * 3;
        for col in 0..w {
            let s = src_row + col * 2;
            if s + 1 >= src.len() {
                break;
            }
            let v = u16::from_le_bytes([src[s], src[s + 1]]) as u32;
            let v8 = if use_stretch {
                ((v.saturating_sub(lo) * 255) / span).min(255) as u8
            } else {
                ((v * 255) / bit_ceil).min(255) as u8
            };
            let d = dst_row + col * 3;
            rgb[d] = v8;
            rgb[d + 1] = v8;
            rgb[d + 2] = v8;
        }
    }
    rgb
}

/// Detects pitch-black or ultra-low-variance IR frames that indicate the IR LED illuminator
/// did not fire (e.g. missing `linux-enable-ir-emitter` quirk on Linux laptops).
pub fn is_ir_frame_emitter_off(rgb: &[u8]) -> bool {
    let n_pixels = rgb.len() / 3;
    if n_pixels == 0 {
        return true;
    }
    let step = if n_pixels > 4096 { 4 } else { 1 };
    let mut hist = [0u32; 256];
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut count = 0u64;

    let mut px = 0usize;
    while px < n_pixels {
        let v = rgb[px * 3];
        hist[v as usize] = hist[v as usize].saturating_add(1);
        let vf = v as f64;
        sum += vf;
        sum_sq += vf * vf;
        count += 1;
        px += step;
    }
    if count == 0 {
        return true;
    }

    let mean = sum / count as f64;
    let var = (sum_sq / count as f64 - mean * mean).max(0.0);
    let std = var.sqrt();

    let p99_target = ((count * 99).div_ceil(100)).max(1);
    let mut cum = 0u64;
    let mut p99 = 255u8;
    for (val, &cnt) in hist.iter().enumerate() {
        cum += cnt as u64;
        if cum >= p99_target {
            p99 = val as u8;
            break;
        }
    }

    (mean < 4.0 && p99 < 12) || (mean < 12.0 && std < 2.0)
}

/// Fast strided mean luma estimate (`0.0..=255.0`) used for IR strobe-off detection.
pub fn frame_mean_luma(rgb: &[u8]) -> f32 {
    let n_pixels = rgb.len() / 3;
    if n_pixels == 0 {
        return 0.0;
    }
    let step = if n_pixels > 4096 { 4 } else { 1 };
    let mut sum = 0.0f64;
    let mut count = 0u64;
    let mut px = 0usize;
    while px < n_pixels {
        let i = px * 3;
        let luma =
            0.299 * rgb[i] as f64 + 0.587 * rgb[i + 1] as f64 + 0.114 * rgb[i + 2] as f64;
        sum += luma;
        count += 1;
        px += step;
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrStrobeAction {
    /// Lit IR frame; process normally.
    Process,
    /// Pitch-black or dim emitter-off strobe frame; skip without resetting state or tripping PAD.
    SkipDarkFrame,
    /// No lit IR frame arrived within the initial warmup window (IR emitter likely disabled).
    EmitterOffAbort,
}

/// Filters strobed IR emitter-off frames (both pitch-black frames in dark rooms and dim
/// ambient frames `< 45%` of peak lit IR brightness in lit rooms) across verification and
/// enrollment sessions.
#[derive(Debug, Clone)]
pub struct IrStrobeTracker {
    initial_dark_limit: usize,
    dark_streak: usize,
    dim_streak: usize,
    saw_lit: bool,
    peak_luma: f32,
}

impl IrStrobeTracker {
    pub fn new(initial_dark_limit: usize) -> Self {
        Self {
            initial_dark_limit: initial_dark_limit.max(1),
            dark_streak: 0,
            dim_streak: 0,
            saw_lit: false,
            peak_luma: 0.0,
        }
    }

    pub fn observe(&mut self, rgb: &[u8]) -> IrStrobeAction {
        if is_ir_frame_emitter_off(rgb) {
            self.dark_streak += 1;
            if !self.saw_lit && self.dark_streak >= self.initial_dark_limit {
                return IrStrobeAction::EmitterOffAbort;
            }
            return IrStrobeAction::SkipDarkFrame;
        }

        let luma = frame_mean_luma(rgb);
        if self.saw_lit && self.peak_luma >= 45.0 && luma < self.peak_luma * 0.45 {
            self.dim_streak += 1;
            if self.dim_streak < 12 {
                return IrStrobeAction::SkipDarkFrame;
            }
            // Sustained dimmer scene (e.g. user stepped back): re-baseline cleanly.
            self.peak_luma = luma;
            self.dim_streak = 0;
        } else {
            self.saw_lit = true;
            self.dark_streak = 0;
            self.dim_streak = 0;
            self.peak_luma = self.peak_luma.max(luma);
        }
        IrStrobeAction::Process
    }

    pub fn emitter_never_lit(&self) -> bool {
        !self.saw_lit && self.dark_streak > 0
    }
}

pub fn is_ir_v4l2_pixfmt(pixfmt: u32) -> bool {
    matches!(
        pixfmt,
        V4L2_PIX_FMT_GREY | V4L2_PIX_FMT_Y16 | V4L2_PIX_FMT_Y10 | V4L2_PIX_FMT_Y12
    )
}

pub fn frame_modality_for_v4l2_pixfmt(pixfmt: u32) -> FrameModality {
    match pixfmt {
        V4L2_PIX_FMT_GREY => FrameModality::IrGray8,
        V4L2_PIX_FMT_Y16 | V4L2_PIX_FMT_Y10 | V4L2_PIX_FMT_Y12 => FrameModality::IrGray16,
        _ => FrameModality::Rgb,
    }
}

/// Resolves the effective `FrameModality` for an open V4L2 device.
///
/// Native monochrome formats (`GREY`/`Y16`/`Y10`/`Y12`) always map to IR. Many laptop IR
/// cameras (ThinkPad/Dell/HP/Lenovo UVC IR modules) pack monochrome IR inside `YUYV` or `MJPG`;
/// when opened with `CameraModality::Ir` on a kernel-verified IR device card name, classify
/// those frames as `IrGray8` so IR PAD and strobe filtering apply instead of RGB PAD.
pub fn resolve_v4l2_frame_modality(
    pixelformat: u32,
    requested_modality: CameraModality,
    card_name: &str,
) -> FrameModality {
    let by_fmt = frame_modality_for_v4l2_pixfmt(pixelformat);
    if by_fmt.is_ir() {
        return by_fmt;
    }
    if requested_modality == CameraModality::Ir
        && camera_pin::is_ir_or_depth_sensor_name(card_name)
    {
        return FrameModality::IrGray8;
    }
    FrameModality::Rgb
}

/// Decodes raw V4L2 single-planar or multi-planar frame slices into packed RGB24.
pub fn decode_v4l2_planes_to_rgb24(
    pixelformat: u32,
    width: u32,
    height: u32,
    planes: &[&[u8]],
    strides: &[u32],
) -> Result<Vec<u8>, CaptureError> {
    let p0 = planes.first().copied().unwrap_or(&[]);
    let s0 = strides.first().copied().unwrap_or(0);
    match pixelformat {
        V4L2_PIX_FMT_YUYV => Ok(yuyv_to_rgb24_strided(p0, width, height, s0)),
        V4L2_PIX_FMT_UYVY => Ok(uyvy_to_rgb24(p0, width, height, s0)),
        V4L2_PIX_FMT_RGB24 => Ok(rgb24_to_rgb24(p0, width, height, s0)),
        V4L2_PIX_FMT_BGR24 => Ok(bgr24_to_rgb24(p0, width, height, s0)),
        V4L2_PIX_FMT_GREY => Ok(grey8_to_rgb24(p0, width, height, s0)),
        V4L2_PIX_FMT_Y16 | V4L2_PIX_FMT_Y10 | V4L2_PIX_FMT_Y12 => {
            Ok(y16_to_rgb24_adaptive(p0, width, height, s0))
        }
        V4L2_PIX_FMT_NV12 | V4L2_PIX_FMT_NV12M => {
            let y_stride = s0.max(width);
            if planes.len() >= 2 {
                let uv_stride = strides.get(1).copied().unwrap_or(y_stride).max(width);
                Ok(nv12_to_rgb24(
                    planes[0], planes[1], width, height, y_stride, uv_stride,
                ))
            } else {
                let y_len = (y_stride as usize).saturating_mul(height as usize);
                let y = p0.get(..y_len.min(p0.len())).unwrap_or(&[]);
                let uv = p0.get(y_len.min(p0.len())..).unwrap_or(&[]);
                Ok(nv12_to_rgb24(y, uv, width, height, y_stride, y_stride))
            }
        }
        V4L2_PIX_FMT_NV21 | V4L2_PIX_FMT_NV21M => {
            let y_stride = s0.max(width);
            if planes.len() >= 2 {
                let vu_stride = strides.get(1).copied().unwrap_or(y_stride).max(width);
                Ok(nv21_to_rgb24(
                    planes[0], planes[1], width, height, y_stride, vu_stride,
                ))
            } else {
                let y_len = (y_stride as usize).saturating_mul(height as usize);
                let y = p0.get(..y_len.min(p0.len())).unwrap_or(&[]);
                let vu = p0.get(y_len.min(p0.len())..).unwrap_or(&[]);
                Ok(nv21_to_rgb24(y, vu, width, height, y_stride, y_stride))
            }
        }
        V4L2_PIX_FMT_YU12 | V4L2_PIX_FMT_YU12M => {
            let y_stride = s0.max(width);
            if planes.len() >= 3 {
                let u_stride = strides
                    .get(1)
                    .copied()
                    .unwrap_or(y_stride / 2)
                    .max(width.div_ceil(2));
                let v_stride = strides
                    .get(2)
                    .copied()
                    .unwrap_or(u_stride)
                    .max(width.div_ceil(2));
                Ok(yu12_to_rgb24(
                    planes[0], planes[1], planes[2], width, height, y_stride, u_stride, v_stride,
                ))
            } else {
                let uv_stride = (y_stride / 2).max(width.div_ceil(2));
                let y_len = (y_stride as usize).saturating_mul(height as usize);
                let uv_len = (uv_stride as usize).saturating_mul((height as usize).div_ceil(2));
                let y = p0.get(..y_len.min(p0.len())).unwrap_or(&[]);
                let u_end = (y_len + uv_len).min(p0.len());
                let u = p0.get(y_len.min(p0.len())..u_end).unwrap_or(&[]);
                let v = p0.get(u_end..).unwrap_or(&[]);
                Ok(yu12_to_rgb24(
                    y, u, v, width, height, y_stride, uv_stride, uv_stride,
                ))
            }
        }
        other => Err(CaptureError::UnsupportedPixelFormat(other)),
    }
}

pub fn is_supported_v4l2_pixfmt_for_modality(pixfmt: u32, modality: CameraModality) -> bool {
    if is_ir_v4l2_pixfmt(pixfmt) {
        return matches!(modality, CameraModality::Ir | CameraModality::Auto);
    }
    matches!(
        pixfmt,
        V4L2_PIX_FMT_MJPEG
            | V4L2_PIX_FMT_YUYV
            | V4L2_PIX_FMT_UYVY
            | V4L2_PIX_FMT_NV12
            | V4L2_PIX_FMT_NV12M
            | V4L2_PIX_FMT_NV21
            | V4L2_PIX_FMT_NV21M
            | V4L2_PIX_FMT_YU12
            | V4L2_PIX_FMT_YU12M
            | V4L2_PIX_FMT_RGB24
            | V4L2_PIX_FMT_BGR24
    )
}

const V4L2_FORMAT_PRIORITY_RGB: &[u32] = &[
    V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_YUYV,
    V4L2_PIX_FMT_UYVY,
    V4L2_PIX_FMT_NV12,
    V4L2_PIX_FMT_NV12M,
    V4L2_PIX_FMT_NV21,
    V4L2_PIX_FMT_NV21M,
    V4L2_PIX_FMT_YU12,
    V4L2_PIX_FMT_YU12M,
    V4L2_PIX_FMT_RGB24,
    V4L2_PIX_FMT_BGR24,
];

const V4L2_FORMAT_PRIORITY_IR: &[u32] = &[
    V4L2_PIX_FMT_GREY,
    V4L2_PIX_FMT_Y16,
    V4L2_PIX_FMT_Y10,
    V4L2_PIX_FMT_Y12,
    V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_YUYV,
    V4L2_PIX_FMT_UYVY,
    V4L2_PIX_FMT_NV12,
    V4L2_PIX_FMT_NV12M,
    V4L2_PIX_FMT_NV21,
    V4L2_PIX_FMT_NV21M,
    V4L2_PIX_FMT_YU12,
    V4L2_PIX_FMT_YU12M,
    V4L2_PIX_FMT_RGB24,
    V4L2_PIX_FMT_BGR24,
];

const V4L2_FORMAT_PRIORITY_AUTO: &[u32] = &[
    V4L2_PIX_FMT_MJPEG,
    V4L2_PIX_FMT_YUYV,
    V4L2_PIX_FMT_UYVY,
    V4L2_PIX_FMT_NV12,
    V4L2_PIX_FMT_NV12M,
    V4L2_PIX_FMT_NV21,
    V4L2_PIX_FMT_NV21M,
    V4L2_PIX_FMT_YU12,
    V4L2_PIX_FMT_YU12M,
    V4L2_PIX_FMT_RGB24,
    V4L2_PIX_FMT_BGR24,
    V4L2_PIX_FMT_GREY,
    V4L2_PIX_FMT_Y16,
    V4L2_PIX_FMT_Y10,
    V4L2_PIX_FMT_Y12,
];

fn v4l2_format_priority(modality: CameraModality) -> &'static [u32] {
    match modality {
        CameraModality::Rgb => V4L2_FORMAT_PRIORITY_RGB,
        CameraModality::Ir => V4L2_FORMAT_PRIORITY_IR,
        CameraModality::Auto => V4L2_FORMAT_PRIORITY_AUTO,
    }
}

pub struct V4l2Camera {
    fd: Option<OwnedFd>,
    pub pin_info: PinnedDeviceInfo,
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    frame_modality: FrameModality,
    buf_type: u32,
    num_planes: usize,
    strides: [u32; VIDEO_MAX_PLANES],
    buffers: Vec<V4l2MappedBuffer>,
    dq_planes: Box<[V4l2Plane; VIDEO_MAX_PLANES]>,
    streaming: bool,
    tj: TurboJpegDecompressor,
}

fn zero_plane() -> V4l2Plane {
    V4l2Plane {
        bytesused: 0,
        length: 0,
        m: V4l2PlaneM { mem_offset: 0 },
        data_offset: 0,
        reserved: [0; 11],
    }
}

/// Two-pass V4L2 format negotiation helper: tries every format in `priority` looking for an
/// exact driver match (`returned_fmt == requested_fmt`) first, because Linux `VIDIOC_S_FMT`
/// coerces unsupported formats to the device default (e.g. `GREY` -> `YUYV`) and returns `0`.
/// Falls back to the first supported coerced format only if no exact match exists.
pub fn negotiate_v4l2_priority<T, F>(
    priority: &[u32],
    modality: CameraModality,
    mut try_set: F,
) -> Option<(u32, T)>
where
    F: FnMut(u32) -> Option<(u32, T)>,
{
    let mut coerced_fallback: Option<u32> = None;
    for &requested in priority {
        if let Some((got, meta)) = try_set(requested) {
            if got == requested && is_supported_v4l2_pixfmt_for_modality(got, modality) {
                return Some((got, meta));
            }
            if coerced_fallback.is_none() && is_supported_v4l2_pixfmt_for_modality(got, modality) {
                coerced_fallback = Some(got);
            }
        }
    }
    if let Some(fb) = coerced_fallback
        && let Some((got, meta)) = try_set(fb)
        && is_supported_v4l2_pixfmt_for_modality(got, modality)
    {
        return Some((got, meta));
    }
    None
}

fn try_negotiate_single_planar(
    raw_fd: i32,
    config: &CameraConfig,
) -> Option<(u32, u32, u32, usize, [u32; VIDEO_MAX_PLANES])> {
    let priority = v4l2_format_priority(config.modality);
    let (pixfmt, (w, h, strides)) = negotiate_v4l2_priority(priority, config.modality, |req| {
        // SAFETY: zeroed union + valid fields.
        let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix = V4l2PixFormat {
            width: config.width,
            height: config.height,
            pixelformat: req,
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
            // SAFETY: `pix` is the active union field for `V4L2_BUF_TYPE_VIDEO_CAPTURE`.
            let pix = unsafe { fmt.fmt.pix };
            let mut strides = [0u32; VIDEO_MAX_PLANES];
            strides[0] = pix.bytesperline;
            Some((pix.pixelformat, (pix.width, pix.height, strides)))
        } else {
            None
        }
    })?;
    Some((w, h, pixfmt, 1, strides))
}

fn try_negotiate_mplane(
    raw_fd: i32,
    config: &CameraConfig,
) -> Option<(u32, u32, u32, usize, [u32; VIDEO_MAX_PLANES])> {
    let priority = v4l2_format_priority(config.modality);
    let (pixfmt, (w, h, num_planes, strides)) =
        negotiate_v4l2_priority(priority, config.modality, |req| {
            // SAFETY: zeroed union + valid fields.
            let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
            fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
            fmt.fmt.pix_mp = V4l2PixFormatMplane {
                width: config.width,
                height: config.height,
                pixelformat: req,
                field: V4L2_FIELD_ANY,
                colorspace: 0,
                plane_fmt: [V4l2PlanePixFormat::default(); VIDEO_MAX_PLANES],
                num_planes: 0,
                flags: 0,
                ycbcr_enc: 0,
                quantization: 0,
                xfer_func: 0,
                reserved: [0; 7],
            };
            if xioctl(raw_fd, VIDIOC_S_FMT, &mut fmt, "VIDIOC_S_FMT").is_ok() {
                // SAFETY: `pix_mp` is the active union field for `V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE`.
                let pix_mp = unsafe { fmt.fmt.pix_mp };
                let num_planes = (pix_mp.num_planes as usize).clamp(1, VIDEO_MAX_PLANES);
                let mut strides = [0u32; VIDEO_MAX_PLANES];
                for p in 0..num_planes {
                    strides[p] = pix_mp.plane_fmt[p].bytesperline;
                }
                Some((
                    pix_mp.pixelformat,
                    (pix_mp.width, pix_mp.height, num_planes, strides),
                ))
            } else {
                None
            }
        })?;
    Some((w, h, pixfmt, num_planes, strides))
}

impl V4l2Camera {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        let (fd, pin_info) = camera_pin::open_pinned_device(config)?;
        let raw_fd = fd.as_raw_fd();

        let has_sp = (pin_info.capabilities & V4L2_CAP_VIDEO_CAPTURE) != 0;
        let has_mp = (pin_info.capabilities & V4L2_CAP_VIDEO_CAPTURE_MPLANE) != 0;

        let (buf_type, width, height, pixelformat, num_planes, strides) = if has_sp {
            if let Some((w, h, fmt, np, st)) = try_negotiate_single_planar(raw_fd, config) {
                (V4L2_BUF_TYPE_VIDEO_CAPTURE, w, h, fmt, np, st)
            } else if has_mp {
                let (w, h, fmt, np, st) = try_negotiate_mplane(raw_fd, config)
                    .ok_or(CaptureError::UnsupportedPixelFormat(0))?;
                (V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE, w, h, fmt, np, st)
            } else {
                return Err(CaptureError::UnsupportedPixelFormat(0));
            }
        } else if has_mp {
            let (w, h, fmt, np, st) = try_negotiate_mplane(raw_fd, config)
                .ok_or(CaptureError::UnsupportedPixelFormat(0))?;
            (V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE, w, h, fmt, np, st)
        } else {
            return Err(CaptureError::Pin(PinError::MissingCaptureCap {
                device: pin_info.device_path.display().to_string(),
                caps: pin_info.capabilities,
            }));
        };

        // Best-effort FPS configuration (some cameras ignore S_PARM).
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.type_ = buf_type;
        parm.parm.capture.timeperframe = V4l2Fract {
            numerator: 1,
            denominator: config.fps.max(1),
        };
        let _ = xioctl(raw_fd, VIDIOC_S_PARM, &mut parm, "VIDIOC_S_PARM");

        // Request 4 mmap ring buffers.
        let mut req = V4l2RequestBuffers {
            count: 4,
            type_: buf_type,
            memory: V4L2_MEMORY_MMAP,
            capabilities: 0,
            flags: 0,
            reserved: [0; 3],
        };
        xioctl(raw_fd, VIDIOC_REQBUFS, &mut req, "VIDIOC_REQBUFS")?;
        if req.count == 0 {
            return Err(CaptureError::NoBuffersAllocated);
        }

        let mut buffers: Vec<V4l2MappedBuffer> = Vec::with_capacity(req.count as usize);
        for idx in 0..req.count {
            let mut qbuf_planes = Box::new([zero_plane(); VIDEO_MAX_PLANES]);
            let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
            buf.type_ = buf_type;
            buf.memory = V4L2_MEMORY_MMAP;
            buf.index = idx;
            if buf_type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE {
                buf.length = num_planes as u32;
                buf.m.planes = qbuf_planes.as_mut_ptr() as *mut c_void;
            }
            xioctl(raw_fd, VIDIOC_QUERYBUF, &mut buf, "VIDIOC_QUERYBUF")?;

            let mut mapped_planes = Vec::with_capacity(num_planes);
            if buf_type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE {
                for p in 0..num_planes {
                    let offset = unsafe { qbuf_planes[p].m.mem_offset };
                    let length = qbuf_planes[p].length as usize;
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
                    mapped_planes.push(MmapBuffer {
                        ptr: ptr as *mut u8,
                        length,
                    });
                }
            } else {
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
                mapped_planes.push(MmapBuffer {
                    ptr: ptr as *mut u8,
                    length,
                });
            }

            buffers.push(V4l2MappedBuffer {
                planes: mapped_planes,
                qbuf_planes,
            });
        }

        let frame_modality =
            resolve_v4l2_frame_modality(pixelformat, config.modality, &pin_info.card);
        let mut cam = Self {
            fd: Some(fd),
            pin_info,
            width,
            height,
            pixelformat,
            frame_modality,
            buf_type,
            num_planes,
            strides,
            buffers,
            dq_planes: Box::new([zero_plane(); VIDEO_MAX_PLANES]),
            streaming: false,
            tj: TurboJpegDecompressor::new()?,
        };

        for idx in 0..cam.buffers.len() {
            cam.qbuf(raw_fd, idx)?;
        }

        let mut start_type = buf_type;
        xioctl(raw_fd, VIDIOC_STREAMON, &mut start_type, "VIDIOC_STREAMON")?;
        cam.streaming = true;
        Ok(cam)
    }

    fn qbuf(&mut self, raw_fd: i32, idx: usize) -> Result<(), CaptureError> {
        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = self.buf_type;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.index = idx as u32;
        if self.buf_type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE {
            for p in 0..self.num_planes {
                self.buffers[idx].qbuf_planes[p].bytesused = 0;
                self.buffers[idx].qbuf_planes[p].data_offset = 0;
            }
            buf.length = self.num_planes as u32;
            buf.m.planes = self.buffers[idx].qbuf_planes.as_mut_ptr() as *mut c_void;
        }
        xioctl(raw_fd, VIDIOC_QBUF, &mut buf, "VIDIOC_QBUF")
    }

    fn dqbuf(&mut self, raw_fd: i32) -> Result<V4l2Buffer, CaptureError> {
        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = self.buf_type;
        buf.memory = V4L2_MEMORY_MMAP;
        if self.buf_type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE {
            *self.dq_planes = [zero_plane(); VIDEO_MAX_PLANES];
            buf.length = self.num_planes as u32;
            buf.m.planes = self.dq_planes.as_mut_ptr() as *mut c_void;
        }
        xioctl(raw_fd, VIDIOC_DQBUF, &mut buf, "VIDIOC_DQBUF")?;
        Ok(buf)
    }

    fn poll_readable(&self, timeout_ms: i32) -> Result<bool, CaptureError> {
        let fd = self.fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
        poll_fd_readable(fd, timeout_ms)
    }

    /// Drains any already-queued stale frames from the V4L2 ring buffer so the next read is fresh.
    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        let raw_fd = self.fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
        let mut drained = 0usize;
        for _ in 0..16 {
            if !self.poll_readable(0)? {
                break;
            }
            let buf = self.dqbuf(raw_fd)?;
            let idx = buf.index as usize;
            if idx < self.buffers.len() {
                self.qbuf(raw_fd, idx)?;
            }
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

        let mut buf = self.dqbuf(raw_fd)?;
        let mut stale_dropped = 0usize;
        if drop_stale {
            for _ in 0..16 {
                if !self.poll_readable(0)? {
                    break;
                }
                let idx = buf.index as usize;
                if idx < self.buffers.len() {
                    self.qbuf(raw_fd, idx)?;
                }
                buf = self.dqbuf(raw_fd)?;
                stale_dropped += 1;
            }
        }

        let ts_ns = monotonic_ns();
        let seq = buf.sequence;
        let idx = buf.index as usize;

        let decode_res = if idx < self.buffers.len() {
            if self.buf_type == V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE {
                let mut plane_slices: Vec<&[u8]> = Vec::with_capacity(self.num_planes);
                for p in 0..self.num_planes.min(self.buffers[idx].planes.len()) {
                    let mapped = &self.buffers[idx].planes[p];
                    let data_offset = self.dq_planes[p].data_offset as usize;
                    let bytesused = self.dq_planes[p].bytesused as usize;
                    let end = if bytesused == 0 {
                        mapped.length
                    } else {
                        bytesused.min(mapped.length)
                    };
                    let start = data_offset.min(end);
                    // SAFETY: `mapped.ptr` is mmap'd for `mapped.length`, and `start <= end <= mapped.length`.
                    let slice = unsafe {
                        std::slice::from_raw_parts(mapped.ptr.add(start), end - start)
                    };
                    plane_slices.push(slice);
                }
                if self.pixelformat == V4L2_PIX_FMT_MJPEG {
                    let p0 = plane_slices.first().copied().unwrap_or(&[]);
                    self.tj.decode_rgb(p0)
                } else {
                    decode_v4l2_planes_to_rgb24(
                        self.pixelformat,
                        self.width,
                        self.height,
                        &plane_slices,
                        &self.strides[..self.num_planes],
                    )
                    .map(|rgb| (rgb, self.width, self.height))
                }
            } else {
                let bytesused = buf.bytesused as usize;
                let mapped = &self.buffers[idx].planes[0];
                let cap_len = bytesused.min(mapped.length);
                // SAFETY: `idx` is within mapped buffers and `cap_len <= length`.
                let slice = unsafe { std::slice::from_raw_parts(mapped.ptr, cap_len) };
                if self.pixelformat == V4L2_PIX_FMT_MJPEG {
                    self.tj.decode_rgb(slice)
                } else {
                    decode_v4l2_planes_to_rgb24(
                        self.pixelformat,
                        self.width,
                        self.height,
                        &[slice],
                        &[self.strides[0]],
                    )
                    .map(|rgb| (rgb, self.width, self.height))
                }
            }
        } else {
            Err(CaptureError::Replay(format!(
                "invalid V4L2 buffer index {idx}"
            )))
        };

        // Always re-queue buffer before propagating decode errors.
        let q_res = if idx < self.buffers.len() {
            self.qbuf(raw_fd, idx)
        } else {
            Ok(())
        };
        let (rgb, width, height) = decode_res?;
        q_res?;

        let modality = self.frame_modality;

        Ok((
            CapturedFrame {
                rgb,
                width,
                height,
                timestamp_mono_ns: ts_ns,
                sequence: seq,
                modality,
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
                let mut buf_type = self.buf_type;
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

fn poll_fd_readable(fd: i32, timeout_ms: i32) -> Result<bool, CaptureError> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: valid `pollfd` pointer.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            return Ok((pfd.revents & (libc::POLLIN | libc::POLLHUP)) != 0);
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

fn terminate_child(child: &mut Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        // SAFETY: valid child PID spawned by this process.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if pid > 0 {
        // SAFETY: valid child PID that ignored SIGTERM.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    let _ = child.wait();
}

enum PipeStreamSource {
    Fd {
        read_fd: Option<OwnedFd>,
        child: Option<Child>,
    },
    #[cfg(any(test, feature = "test-camera"))]
    Mock(Box<dyn Read + Send>),
}

impl PipeStreamSource {
    fn read_exact_with_timeout(
        &mut self,
        pending: &mut Vec<u8>,
        needed: usize,
        timeout_ms: i32,
        backend: &'static str,
        stderr_tail: Option<&Arc<Mutex<String>>>,
    ) -> Result<Vec<u8>, CaptureError> {
        match self {
            Self::Fd { read_fd, .. } => {
                let fd = read_fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
                let deadline = if timeout_ms >= 0 {
                    Some(Instant::now() + Duration::from_millis(timeout_ms as u64))
                } else {
                    None
                };

                let mut tmp = [0u8; 65536];
                while pending.len() < needed {
                    let rem_ms = match deadline {
                        Some(dl) => {
                            let now = Instant::now();
                            if now >= dl {
                                return Err(CaptureError::Timeout(timeout_ms));
                            }
                            (dl - now).as_millis().min(i32::MAX as u128) as i32
                        }
                        None => -1,
                    };
                    if !poll_fd_readable(fd, rem_ms)? {
                        return Err(CaptureError::Timeout(timeout_ms));
                    }
                    // SAFETY: `fd` is open and `tmp` is writable for `tmp.len()` bytes.
                    let n = unsafe {
                        libc::read(fd, tmp.as_mut_ptr() as *mut c_void, tmp.len())
                    };
                    if n < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EINTR)
                            || err.raw_os_error() == Some(libc::EAGAIN)
                        {
                            continue;
                        }
                        return Err(CaptureError::Backend {
                            backend,
                            message: format!("pipe read failed: {err}"),
                        });
                    }
                    if n == 0 {
                        let diag = stderr_tail
                            .and_then(|s| s.lock().ok())
                            .and_then(|s| select_meaningful_stderr_line(&s));
                        if let Some(msg) = diag
                            && pending.is_empty()
                        {
                            return Err(CaptureError::Backend {
                                backend,
                                message: format!("stream ended prematurely: {msg}"),
                            });
                        }
                        return Err(CaptureError::EndOfStream);
                    }
                    pending.extend_from_slice(&tmp[..n as usize]);
                }

                Ok(pending.drain(..needed).collect())
            }
            #[cfg(any(test, feature = "test-camera"))]
            Self::Mock(reader) => {
                let mut tmp = [0u8; 65536];
                while pending.len() < needed {
                    let want = (needed - pending.len()).min(tmp.len());
                    let n = reader.read(&mut tmp[..want]).map_err(|e| CaptureError::Backend {
                        backend,
                        message: format!("mock stream read failed: {e}"),
                    })?;
                    if n == 0 {
                        return Err(CaptureError::EndOfStream);
                    }
                    pending.extend_from_slice(&tmp[..n]);
                }
                Ok(pending.drain(..needed).collect())
            }
        }
    }

    fn drain_available(&mut self, pending: &mut Vec<u8>, frame_size: usize) -> Result<usize, CaptureError> {
        if frame_size == 0 {
            return Ok(0);
        }
        match self {
            Self::Fd { read_fd, .. } => {
                let fd = read_fd.as_ref().ok_or(CaptureError::Closed)?.as_raw_fd();
                let mut tmp = [0u8; 65536];
                for _ in 0..8 {
                    if !poll_fd_readable(fd, 0)? {
                        break;
                    }
                    // SAFETY: `fd` is open and `tmp` is writable.
                    let n = unsafe { libc::read(fd, tmp.as_mut_ptr() as *mut c_void, tmp.len()) };
                    if n <= 0 {
                        break;
                    }
                    pending.extend_from_slice(&tmp[..n as usize]);
                    if pending.len() >= frame_size * 4 {
                        break;
                    }
                }
                let complete = pending.len() / frame_size;
                if complete > 0 {
                    pending.drain(..complete * frame_size);
                }
                Ok(complete)
            }
            #[cfg(any(test, feature = "test-camera"))]
            Self::Mock(_) => Ok(0),
        }
    }

    fn close(&mut self) {
        match self {
            Self::Fd { read_fd, child } => {
                drop(read_fd.take());
                if let Some(mut c) = child.take() {
                    terminate_child(&mut c);
                }
            }
            #[cfg(any(test, feature = "test-camera"))]
            Self::Mock(_) => {}
        }
    }
}

impl Drop for PipeStreamSource {
    fn drop(&mut self) {
        self.close();
    }
}

fn command_in_path(bin: &str) -> bool {
    if Path::new(bin).is_absolute() {
        return Path::new(bin).is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

fn gst_element_available(element: &str) -> bool {
    if !command_in_path("gst-launch-1.0") || !command_in_path("gst-inspect-1.0") {
        return false;
    }
    Command::new("gst-inspect-1.0")
        .arg(element)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Extracts the most actionable error line from camera subprocess stderr,
/// skipping harmless Mesa shader-cache notices caused by `ProtectSystem=strict`.
pub fn select_meaningful_stderr_line(stderr: &str) -> Option<String> {
    let mut non_benign: Vec<&str> = Vec::new();
    let mut error_lines: Vec<&str> = Vec::new();
    let mut fallback_last: Option<&str> = None;

    for raw in stderr.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        fallback_last = Some(line);
        let lower = line.to_ascii_lowercase();
        let is_benign_mesa = lower.contains("shader cache")
            || lower.contains("failed to create /root/.cache")
            || lower.contains("mesa-loader")
            || lower.contains("libgl error");
        if is_benign_mesa {
            continue;
        }
        non_benign.push(line);
        if lower.contains("error")
            || lower.contains("fatal")
            || lower.contains("failed")
            || lower.contains("dma-heap")
            || lower.contains("allocation failure")
            || lower.contains("cannot allocate")
        {
            error_lines.push(line);
        }
    }

    error_lines
        .last()
        .copied()
        .or_else(|| non_benign.last().copied())
        .or(fallback_last)
        .map(str::to_string)
}

fn spawn_bounded_stderr_drain(mut stderr: impl Read + Send + 'static) -> Arc<Mutex<String>> {
    let buf = Arc::new(Mutex::new(String::new()));
    let buf_clone = Arc::clone(&buf);
    std::thread::spawn(move || {
        let mut tmp = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut tmp) {
            if n == 0 {
                break;
            }
            if let Ok(mut guard) = buf_clone.lock() {
                if guard.len() < 16 * 1024 {
                    guard.push_str(&String::from_utf8_lossy(&tmp[..n]));
                }
            }
        }
    });
    buf
}

// ============================================================================
// libcamera Backend (zero C++ link-time dependency)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibcameraCameraInfo {
    pub id: String,
    pub model: String,
    pub location: Option<String>,
    pub raw_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CamStreamFormat {
    pub width: u32,
    pub height: u32,
    pub pixelformat: String,
    pub stride: Option<u32>,
}

fn normalize_libcamera_location_token(raw: &str) -> Option<String> {
    let lower = raw.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("back") || lower.contains("rear") {
        Some("back".to_string())
    } else if lower.contains("front") || lower.contains("user") {
        Some("front".to_string())
    } else if lower.contains("external") || lower.contains("usb") {
        Some("external".to_string())
    } else {
        None
    }
}

/// Parses libcamera's authoritative `Location` property from `cam -c <id> -p` / `cam -l -p` output.
pub fn parse_libcamera_location_property(props_stdout: &str) -> Option<String> {
    for line in props_stdout.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        if let Some((_, rhs)) = t.split_once('=')
            && (lower.starts_with("location") || lower.contains(".location"))
            && let Some(norm) = normalize_libcamera_location_token(rhs)
        {
            return Some(norm);
        }
        if let Some((_, rhs)) = t.split_once(':')
            && lower.starts_with("location")
            && let Some(norm) = normalize_libcamera_location_token(rhs)
        {
            return Some(norm);
        }
    }
    None
}

fn infer_libcamera_location(model: &str, id: &str) -> Option<String> {
    let combo = format!("{} {}", model.to_ascii_lowercase(), id.to_ascii_lowercase());
    // Check explicit back/rear before front, and never treat "internal" alone as front:
    // libcamera names rear sensors "Internal back camera" on devices like Surface Pro 11.
    if combo.contains("back") || combo.contains("rear") || combo.contains("camb") {
        Some("back".to_string())
    } else if combo.contains("front") || combo.contains("camf") || combo.contains("user") {
        Some("front".to_string())
    } else if combo.contains("external") || combo.contains("usb") {
        Some("external".to_string())
    } else {
        None
    }
}

pub fn parse_cam_list_output(stdout: &str) -> Vec<LibcameraCameraInfo> {
    let mut out: Vec<LibcameraCameraInfo> = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        // Support indented `Location = CameraLocationFront` lines from `cam -l -p` output.
        if (line.starts_with(' ') || line.starts_with('\t'))
            && let Some(last) = out.last_mut()
            && let Some(loc) = parse_libcamera_location_property(trimmed)
        {
            last.location = Some(loc);
            continue;
        }
        let Some((prefix, rest)) = trimmed.split_once(':') else {
            continue;
        };
        if prefix.trim().is_empty() || !prefix.trim().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let rest = rest.trim();
        let Some(open_paren) = rest.rfind('(') else {
            continue;
        };
        if !rest.ends_with(')') || open_paren == 0 && rest.starts_with('(') {
            let id = rest[open_paren + 1..rest.len().saturating_sub(1)]
                .trim()
                .to_string();
            if id.is_empty() {
                continue;
            }
            out.push(LibcameraCameraInfo {
                location: infer_libcamera_location(&id, &id),
                model: id.clone(),
                id,
                raw_line: trimmed.to_string(),
            });
            continue;
        }
        let id = rest[open_paren + 1..rest.len() - 1].trim().to_string();
        if id.is_empty() {
            continue;
        }
        let model_raw = rest[..open_paren].trim().trim_matches('\'').trim();
        let model = if model_raw.is_empty() {
            id.clone()
        } else {
            model_raw.to_string()
        };
        let location = infer_libcamera_location(&model, &id);
        out.push(LibcameraCameraInfo {
            id,
            model,
            location,
            raw_line: trimmed.to_string(),
        });
    }
    out
}

pub fn parse_gst_device_monitor_output(stdout: &str) -> Vec<LibcameraCameraInfo> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut name = String::new();
    let mut class = String::new();
    let mut cam_name = String::new();
    let mut location: Option<String> = None;

    let flush_block = |out: &mut Vec<LibcameraCameraInfo>,
                       name: &mut String,
                       class: &mut String,
                       cam_name: &mut String,
                       location: &mut Option<String>| {
        if !cam_name.is_empty() && (class.is_empty() || class.contains("Video/Source")) {
            let model = if name.is_empty() {
                cam_name.clone()
            } else {
                name.clone()
            };
            let loc = location
                .take()
                .or_else(|| infer_libcamera_location(&model, cam_name));
            out.push(LibcameraCameraInfo {
                id: cam_name.clone(),
                model,
                location: loc,
                raw_line: format!("libcamerasrc camera-name={cam_name}"),
            });
        }
        name.clear();
        class.clear();
        cam_name.clear();
        *location = None;
    };

    for line in stdout.lines() {
        let t = line.trim();
        if t.starts_with("Device found:") {
            if in_block {
                flush_block(&mut out, &mut name, &mut class, &mut cam_name, &mut location);
            }
            in_block = true;
            continue;
        }
        if !in_block {
            continue;
        }
        if let Some(v) = t.strip_prefix("name  :") {
            name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("class :") {
            class = v.trim().to_string();
        } else if let Some(idx) = t.find("camera-name=") {
            let after = &t[idx + "camera-name=".len()..];
            let token = after
                .trim_start_matches(['"', '\''])
                .split([' ', '"', '\'', '!'])
                .next()
                .unwrap_or("")
                .trim();
            if !token.is_empty() {
                cam_name = token.to_string();
            }
        } else if t.contains("api.libcamera.location")
            && let Some((_, rhs)) = t.split_once('=')
        {
            if let Some(loc) = normalize_libcamera_location_token(rhs) {
                location = Some(loc);
            }
        }
    }
    if in_block {
        flush_block(&mut out, &mut name, &mut class, &mut cam_name, &mut location);
    }
    out
}

fn is_libcamera_virtual_entry(cam: &LibcameraCameraInfo) -> bool {
    let id_lower = cam.id.to_ascii_lowercase();
    let model_lower = cam.model.to_ascii_lowercase();
    if camera_pin::is_virtual_camera_name(&cam.id)
        || camera_pin::is_virtual_camera_name(&cam.model)
        || id_lower.contains("/sys/devices/virtual")
        || id_lower.contains("virtual")
        || model_lower.contains("virtual")
    {
        return true;
    }
    if cam.id.starts_with("/dev/video")
        && let Some(dev_name) = Path::new(&cam.id).file_name().and_then(|n| n.to_str())
    {
        let dev_link = Path::new("/sys/class/video4linux")
            .join(dev_name)
            .join("device");
        if let Ok(resolved) = fs::canonicalize(&dev_link)
            && camera_pin::is_virtual_sysfs_path(&resolved, Path::new("/sys"))
        {
            return true;
        }
    }
    false
}

pub fn filter_and_rank_libcamera_cameras(
    cameras: Vec<LibcameraCameraInfo>,
    config: &CameraConfig,
) -> Result<Vec<LibcameraCameraInfo>, CaptureError> {
    if let Some(pin_id) = config
        .libcamera_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if config.reject_v4l2loopback
            && (camera_pin::is_virtual_camera_name(pin_id)
                || pin_id.to_ascii_lowercase().contains("/sys/devices/virtual"))
        {
            return Err(CaptureError::Pin(PinError::VirtualCameraRejected {
                device: pin_id.to_string(),
                reason: "libcamera_id matches virtual camera".to_string(),
            }));
        }
        let matched: Vec<LibcameraCameraInfo> =
            cameras.into_iter().filter(|c| c.id == pin_id).collect();
        let Some(cam) = matched.into_iter().next() else {
            return Err(CaptureError::Pin(PinError::PlatformMismatch {
                device: pin_id.to_string(),
                detail: format!("pinned libcamera_id '{pin_id}' not found"),
            }));
        };
        if config.reject_v4l2loopback && is_libcamera_virtual_entry(&cam) {
            return Err(CaptureError::Pin(PinError::VirtualCameraRejected {
                device: cam.id,
                reason: format!("virtual libcamera device '{}'", cam.model),
            }));
        }
        return Ok(vec![cam]);
    }

    let had_any = !cameras.is_empty();
    let mut physical = Vec::new();
    let mut virtual_reason = None;
    for cam in cameras {
        if config.reject_v4l2loopback && is_libcamera_virtual_entry(&cam) {
            if virtual_reason.is_none() {
                virtual_reason = Some((cam.id, cam.model));
            }
            continue;
        }
        physical.push(cam);
    }

    if physical.is_empty() {
        if had_any && let Some((vid_id, vid_model)) = virtual_reason {
            if camera_pin::is_loopback_name(&vid_id) || camera_pin::is_loopback_name(&vid_model) {
                return Err(CaptureError::Pin(PinError::V4l2LoopbackRejected {
                    device: vid_id,
                    driver: vid_model,
                }));
            }
            return Err(CaptureError::Pin(PinError::VirtualCameraRejected {
                device: vid_id,
                reason: format!("virtual libcamera device '{vid_model}'"),
            }));
        }
        return Err(CaptureError::Pin(PinError::NoMatchingPlatformDevice));
    }

    physical.sort_by_key(|c| {
        let is_ir = camera_pin::is_ir_or_depth_sensor_name(&c.model)
            || camera_pin::is_ir_or_depth_sensor_name(&c.id);
        let ir_rank = if matches!(config.modality, CameraModality::Ir | CameraModality::Auto) {
            !is_ir
        } else {
            is_ir
        };
        let loc_rank = match c.location.as_deref() {
            Some("front") => 0u8,
            None => 1u8,
            Some("external") => 2u8,
            Some("back") => 3u8,
            Some(_) => 2u8,
        };
        (ir_rank, loc_rank)
    });

    Ok(physical)
}

pub fn discover_libcamera_cameras(
    config: &CameraConfig,
) -> Result<Vec<LibcameraCameraInfo>, CaptureError> {
    let mut raw = Vec::new();
    let has_cam = command_in_path("cam");
    if has_cam
        && let Ok(out) = Command::new("cam").arg("-l").output()
        && out.status.success()
    {
        raw = parse_cam_list_output(&String::from_utf8_lossy(&out.stdout));
        // Enrich with libcamera's authoritative Location property (CameraLocationFront/Back/External)
        // when available so generic names like 'vd55g0' or "Internal ..." rank deterministically.
        for cam in &mut raw {
            if let Ok(prop_out) = Command::new("cam").args(["-c", &cam.id, "-p"]).output()
                && prop_out.status.success()
                && let Some(prop_loc) =
                    parse_libcamera_location_property(&String::from_utf8_lossy(&prop_out.stdout))
            {
                cam.location = Some(prop_loc);
            }
        }
    }
    if raw.is_empty()
        && command_in_path("gst-device-monitor-1.0")
        && let Ok(out) = Command::new("gst-device-monitor-1.0")
            .arg("Video/Source")
            .output()
        && out.status.success()
    {
        raw = parse_gst_device_monitor_output(&String::from_utf8_lossy(&out.stdout));
    }
    if raw.is_empty() && !has_cam && !command_in_path("gst-device-monitor-1.0") {
        return Err(CaptureError::Backend {
            backend: "libcamera",
            message: "'cam' and 'gst-device-monitor-1.0' not found in PATH (install libcamera-tools / gst-plugin-libcamera)".to_string(),
        });
    }
    filter_and_rank_libcamera_cameras(raw, config)
}

#[cfg(any(test, feature = "test-camera"))]
pub fn discover_libcamera_cameras_from_output(
    cam_list_stdout: &str,
    gst_monitor_stdout: Option<&str>,
    config: &CameraConfig,
) -> Result<Vec<LibcameraCameraInfo>, CaptureError> {
    let mut raw = parse_cam_list_output(cam_list_stdout);
    if raw.is_empty()
        && let Some(gst_out) = gst_monitor_stdout
    {
        raw = parse_gst_device_monitor_output(gst_out);
    }
    filter_and_rank_libcamera_cameras(raw, config)
}

pub fn parse_cam_negotiated_format(log_text: &str) -> Option<CamStreamFormat> {
    let mut width = None;
    let mut height = None;
    let mut pixelformat = None;
    let mut stride = None;

    for line in log_text.lines() {
        for raw_tok in line.split_whitespace() {
            let tok = raw_tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']'));
            if let Some((dim_part, fmt_part)) = tok.split_once('-')
                && let Some((w_s, h_s)) = dim_part.split_once('x')
                && let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>())
                && !fmt_part.is_empty()
            {
                width = Some(w);
                height = Some(h);
                pixelformat = Some(fmt_part.to_ascii_uppercase());
            }
        }
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find("stride") {
            let after = &lower[pos + "stride".len()..];
            let num_s: String = after
                .trim_start_matches([':', '=', ' '])
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(st) = num_s.parse::<u32>()
                && st > 0
            {
                stride = Some(st);
            }
        }
    }

    Some(CamStreamFormat {
        width: width?,
        height: height?,
        pixelformat: pixelformat?,
        stride,
    })
}

fn is_ir8_cam_format(upper: &str) -> bool {
    matches!(upper, "GREY" | "GRAY8" | "R8")
}

fn is_ir16_cam_format(upper: &str) -> bool {
    matches!(upper, "Y16" | "R16" | "R10" | "R12" | "Y10" | "Y12" | "GRAY16_LE")
}

fn frame_modality_for_cam_format(pixfmt: &str) -> FrameModality {
    let upper = pixfmt.trim().to_ascii_uppercase();
    if is_ir8_cam_format(&upper) {
        FrameModality::IrGray8
    } else if is_ir16_cam_format(&upper) {
        FrameModality::IrGray16
    } else {
        FrameModality::Rgb
    }
}

fn cam_format_frame_bytes_for_modality(
    fmt: &CamStreamFormat,
    modality: CameraModality,
) -> Result<usize, CaptureError> {
    let upper = fmt.pixelformat.trim().to_ascii_uppercase();
    let allow_ir = matches!(modality, CameraModality::Ir | CameraModality::Auto)
        && (is_ir8_cam_format(&upper) || is_ir16_cam_format(&upper));
    if !allow_ir && camera_pin::is_ir_or_depth_format_name(&fmt.pixelformat) {
        return Err(CaptureError::UnsupportedPixelFormat(0));
    }
    let w = fmt.width as usize;
    let h = fmt.height as usize;
    if w == 0 || h == 0 {
        return Err(CaptureError::Backend {
            backend: "libcamera",
            message: "negotiated zero frame dimensions".to_string(),
        });
    }
    match upper.as_str() {
        "RGB888" | "RGB24" | "BGR888" | "BGR24" => {
            let st = fmt.stride.unwrap_or(fmt.width * 3) as usize;
            Ok(st.max(w * 3) * h)
        }
        "YUYV" | "UYVY" => {
            let st = fmt.stride.unwrap_or(fmt.width * 2) as usize;
            Ok(st.max(w * 2) * h)
        }
        "NV12" | "NV21" | "YU12" | "I420" => {
            let st = fmt.stride.unwrap_or(fmt.width) as usize;
            let y_bytes = st.max(w) * h;
            let uv_rows = h.div_ceil(2);
            let uv_bytes = st.max(w) * uv_rows;
            Ok(y_bytes + uv_bytes)
        }
        "GREY" | "GRAY8" | "R8" if allow_ir => {
            let st = fmt.stride.unwrap_or(fmt.width) as usize;
            Ok(st.max(w) * h)
        }
        "Y16" | "R16" | "R10" | "R12" | "Y10" | "Y12" | "GRAY16_LE" if allow_ir => {
            let st = fmt.stride.unwrap_or(fmt.width * 2) as usize;
            Ok(st.max(w * 2) * h)
        }
        _ => Err(CaptureError::UnsupportedPixelFormat(0)),
    }
}

fn decode_cam_format_frame(fmt: &CamStreamFormat, raw: &[u8]) -> Result<Vec<u8>, CaptureError> {
    let st = fmt.stride.unwrap_or(0);
    match fmt.pixelformat.trim().to_ascii_uppercase().as_str() {
        "RGB888" | "RGB24" => Ok(rgb24_to_rgb24(raw, fmt.width, fmt.height, st)),
        "BGR888" | "BGR24" => Ok(bgr24_to_rgb24(raw, fmt.width, fmt.height, st)),
        "YUYV" => Ok(yuyv_to_rgb24_strided(raw, fmt.width, fmt.height, st)),
        "UYVY" => Ok(uyvy_to_rgb24(raw, fmt.width, fmt.height, st)),
        "NV12" => decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_NV12,
            fmt.width,
            fmt.height,
            &[raw],
            &[st],
        ),
        "NV21" => decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_NV21,
            fmt.width,
            fmt.height,
            &[raw],
            &[st],
        ),
        "YU12" | "I420" => decode_v4l2_planes_to_rgb24(
            V4L2_PIX_FMT_YU12,
            fmt.width,
            fmt.height,
            &[raw],
            &[st],
        ),
        "GREY" | "GRAY8" | "R8" => Ok(grey8_to_rgb24(raw, fmt.width, fmt.height, st)),
        "Y16" | "R16" | "R10" | "R12" | "Y10" | "Y12" | "GRAY16_LE" => {
            Ok(y16_to_rgb24_adaptive(raw, fmt.width, fmt.height, st))
        }
        _ => Err(CaptureError::UnsupportedPixelFormat(0)),
    }
}

fn wait_for_cam_negotiated_format(
    stdout: Option<Box<dyn Read + Send>>,
    stderr: Option<Box<dyn Read + Send>>,
    timeout: Duration,
) -> Result<CamStreamFormat, CaptureError> {
    let stream_count = usize::from(stdout.is_some()) + usize::from(stderr.is_some());
    if stream_count == 0 {
        return Err(CaptureError::Backend {
            backend: "libcamera",
            message: "cam child has neither stdout nor stderr".to_string(),
        });
    }

    let log_state: Arc<(Mutex<(Option<CamStreamFormat>, String, usize)>, Condvar)> =
        Arc::new((Mutex::new((None, String::new(), stream_count)), Condvar::new()));

    let spawn_log_reader =
        |mut stream: Box<dyn Read + Send>,
         state: Arc<(Mutex<(Option<CamStreamFormat>, String, usize)>, Condvar)>| {
            std::thread::spawn(move || {
                let mut tmp = [0u8; 4096];
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&tmp[..n]);
                    if let Ok(mut guard) = state.0.lock() {
                        if guard.1.len() < 32 * 1024 {
                            guard.1.push_str(&chunk);
                        }
                        if guard.0.is_none()
                            && let Some(parsed) = parse_cam_negotiated_format(&guard.1)
                        {
                            guard.0 = Some(parsed);
                            state.1.notify_all();
                        }
                    }
                }
                if let Ok(mut guard) = state.0.lock() {
                    guard.2 = guard.2.saturating_sub(1);
                    state.1.notify_all();
                }
            });
        };

    if let Some(out) = stdout {
        spawn_log_reader(out, Arc::clone(&log_state));
    }
    if let Some(err) = stderr {
        spawn_log_reader(err, Arc::clone(&log_state));
    }

    let deadline = Instant::now() + timeout;
    let mut guard = log_state.0.lock().expect("cam log mutex poisoned");
    while guard.0.is_none() && guard.2 > 0 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let (g, _) = log_state
            .1
            .wait_timeout(guard, deadline - now)
            .expect("cam log condvar poisoned");
        guard = g;
    }
    match guard.0.clone() {
        Some(fmt) => Ok(fmt),
        None => {
            let diag = guard.1.trim().to_string();
            Err(CaptureError::Backend {
                backend: "libcamera",
                message: if diag.is_empty() {
                    "cam exited or timed out before reporting stream format".to_string()
                } else {
                    format!("cam did not report stream format: {diag}")
                },
            })
        }
    }
}

pub struct LibcameraCamera {
    pub pin_info: PinnedDeviceInfo,
    pub format: CamStreamFormat,
    frame_bytes: usize,
    source: PipeStreamSource,
    pending: Vec<u8>,
    stderr_tail: Option<Arc<Mutex<String>>>,
    sequence: u32,
    closed: bool,
}

impl LibcameraCamera {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        let cameras = discover_libcamera_cameras(config)?;
        let selected = cameras
            .into_iter()
            .next()
            .ok_or(CaptureError::Pin(PinError::NoMatchingPlatformDevice))?;

        let pin_info = PinnedDeviceInfo {
            device_path: PathBuf::from(&selected.id),
            driver: config
                .driver
                .clone()
                .unwrap_or_else(|| "libcamera".to_string()),
            card: selected.model.clone(),
            bus_info: selected.id.clone(),
            vendor_id: String::new(),
            product_id: String::new(),
            serial: None,
            capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
        };

        if gst_element_available("libcamerasrc") {
            return Self::open_gst_libcamerasrc(config, &selected, pin_info);
        }
        if command_in_path("cam") {
            return Self::open_cam_cli(config, &selected, pin_info);
        }

        Err(CaptureError::Backend {
            backend: "libcamera",
            message: "neither gst-launch-1.0 (libcamerasrc) nor cam (libcamera-tools) is available"
                .to_string(),
        })
    }

    fn open_gst_libcamerasrc(
        config: &CameraConfig,
        selected: &LibcameraCameraInfo,
        pin_info: PinnedDeviceInfo,
    ) -> Result<Self, CaptureError> {
        let want_ir_gray = config.modality != CameraModality::Rgb
            && (config.modality == CameraModality::Ir
                || camera_pin::is_ir_or_depth_sensor_name(&selected.model)
                || camera_pin::is_ir_or_depth_sensor_name(&selected.id));
        let (gst_fmt, cam_fmt, stride) = if want_ir_gray {
            ("GRAY8", "GRAY8", config.width)
        } else {
            ("RGB", "RGB888", config.width * 3)
        };
        let caps_str = format!(
            "video/x-raw,format={gst_fmt},width={},height={}",
            config.width, config.height
        );
        let mut child = Command::new("gst-launch-1.0")
            .args([
                "-q",
                "libcamerasrc",
                &format!("camera-name={}", selected.id),
                "!",
                "videoconvert",
                "!",
                "videoscale",
                "!",
                &caps_str,
                "!",
                "fdsink",
                "fd=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| CaptureError::Backend {
                backend: "libcamera",
                message: format!("failed to spawn gst-launch-1.0: {e}"),
            })?;

        let stdout = child.stdout.take().ok_or_else(|| CaptureError::Backend {
            backend: "libcamera",
            message: "gst-launch-1.0 stdout missing".to_string(),
        })?;
        let stderr_tail = child.stderr.take().map(spawn_bounded_stderr_drain);
        let read_fd = OwnedFd::from(stdout);

        let format = CamStreamFormat {
            width: config.width,
            height: config.height,
            pixelformat: cam_fmt.to_string(),
            stride: Some(stride),
        };
        let frame_bytes = cam_format_frame_bytes_for_modality(&format, config.modality)?;

        Ok(Self {
            pin_info,
            format,
            frame_bytes,
            source: PipeStreamSource::Fd {
                read_fd: Some(read_fd),
                child: Some(child),
            },
            pending: Vec::with_capacity(frame_bytes),
            stderr_tail,
            sequence: 0,
            closed: false,
        })
    }

    fn open_cam_cli(
        config: &CameraConfig,
        selected: &LibcameraCameraInfo,
        pin_info: PinnedDeviceInfo,
    ) -> Result<Self, CaptureError> {
        let mut fds = [0i32; 2];
        // SAFETY: valid 2-int buffer for pipe creation.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(CaptureError::Backend {
                backend: "libcamera",
                message: format!("pipe failed: {}", std::io::Error::last_os_error()),
            });
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_raw = fds[1];
        // Set FD_CLOEXEC on parent read end so child doesn't inherit it.
        // SAFETY: `read_fd` is valid.
        unsafe {
            libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }

        let mut cmd = Command::new("cam");
        cmd.args([
            "-c",
            &selected.id,
            "-C",
            "-s",
            &format!("width={},height={}", config.width, config.height),
            "--file",
            &format!("/dev/fd/{write_raw}"),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        // Clear FD_CLOEXEC on the inherited write FD inside the child process before exec.
        // SAFETY: `pre_exec` invokes async-signal-safe `fcntl` on `write_raw`.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(write_raw, libc::F_SETFD, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let spawn_res = cmd.spawn();
        // Always close parent's copy of write_fd immediately so EOF propagates when child exits.
        // SAFETY: `write_raw` was returned by `pipe()`.
        unsafe {
            libc::close(write_raw);
        }

        let mut child = spawn_res.map_err(|e| CaptureError::Backend {
            backend: "libcamera",
            message: format!("failed to spawn cam: {e}"),
        })?;

        let stdout = child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>);
        let stderr = child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>);

        let negotiated = match wait_for_cam_negotiated_format(stdout, stderr, Duration::from_secs(4))
        {
            Ok(fmt) => fmt,
            Err(e) => {
                terminate_child(&mut child);
                return Err(e);
            }
        };

        let frame_bytes = match cam_format_frame_bytes_for_modality(&negotiated, config.modality) {
            Ok(sz) => sz,
            Err(e) => {
                terminate_child(&mut child);
                return Err(e);
            }
        };

        Ok(Self {
            pin_info,
            format: negotiated,
            frame_bytes,
            source: PipeStreamSource::Fd {
                read_fd: Some(read_fd),
                child: Some(child),
            },
            pending: Vec::with_capacity(frame_bytes),
            stderr_tail: None,
            sequence: 0,
            closed: false,
        })
    }

    #[cfg(any(test, feature = "test-camera"))]
    pub fn open_with_mock_stream_for_modality<R: Read + Send + 'static>(
        pin_info: PinnedDeviceInfo,
        format: CamStreamFormat,
        modality: CameraModality,
        reader: R,
    ) -> Result<Self, CaptureError> {
        let frame_bytes = cam_format_frame_bytes_for_modality(&format, modality)?;
        Ok(Self {
            pin_info,
            format,
            frame_bytes,
            source: PipeStreamSource::Mock(Box::new(reader)),
            pending: Vec::with_capacity(frame_bytes),
            stderr_tail: None,
            sequence: 0,
            closed: false,
        })
    }

    #[cfg(any(test, feature = "test-camera"))]
    pub fn open_with_mock_stream<R: Read + Send + 'static>(
        pin_info: PinnedDeviceInfo,
        format: CamStreamFormat,
        reader: R,
    ) -> Result<Self, CaptureError> {
        Self::open_with_mock_stream_for_modality(pin_info, format, CameraModality::Rgb, reader)
    }

    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        if self.closed {
            return Err(CaptureError::Closed);
        }
        self.source.drain_available(&mut self.pending, self.frame_bytes)
    }

    pub fn next_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        if self.closed {
            return Err(CaptureError::Closed);
        }
        let raw = self.source.read_exact_with_timeout(
            &mut self.pending,
            self.frame_bytes,
            timeout_ms,
            "libcamera",
            self.stderr_tail.as_ref(),
        )?;
        let rgb = decode_cam_format_frame(&self.format, &raw)?;
        let modality = frame_modality_for_cam_format(&self.format.pixelformat);
        let seq = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        Ok(CapturedFrame {
            rgb,
            width: self.format.width,
            height: self.format.height,
            timestamp_mono_ns: monotonic_ns(),
            sequence: seq,
            modality,
        })
    }

    pub fn next_latest_frame_counted(
        &mut self,
        timeout_ms: i32,
    ) -> Result<(CapturedFrame, usize), CaptureError> {
        let dropped = self.drain_stale()?;
        let frame = self.next_frame(timeout_ms)?;
        Ok((frame, dropped))
    }

    pub fn close(mut self) {
        self.closed = true;
        self.source.close();
    }
}

impl Drop for LibcameraCamera {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            self.source.close();
        }
    }
}

// ============================================================================
// PipeWire Backend
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipewireCameraInfo {
    pub node_id: u64,
    pub object_serial: Option<u64>,
    pub node_name: String,
    pub description: String,
    pub media_class: String,
    pub api_driver: Option<String>,
    pub device_path: Option<String>,
    pub libcamera_id: Option<String>,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
}

impl PipewireCameraInfo {
    pub fn target_object(&self) -> String {
        if let Some(serial) = self.object_serial {
            serial.to_string()
        } else {
            self.node_name.clone()
        }
    }
}

pub fn resolve_pipewire_runtime_dir_in(
    pipewire_env: Option<&str>,
    xdg_env: Option<&str>,
    seats_dir: &Path,
    run_user_dir: &Path,
) -> Option<PathBuf> {
    for candidate in [pipewire_env, xdg_env].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.join("pipewire-0").exists() {
                return Some(p);
            }
        }
    }

    // Check active seat0 user if mirud runs as root (`ProtectHome=true`).
    let seat0 = seats_dir.join("seat0");
    if let Ok(raw) = fs::read_to_string(&seat0) {
        for key in ["ACTIVE_UID=", "UID="] {
            for line in raw.lines() {
                if let Some(uid_s) = line.trim().strip_prefix(key) {
                    let uid_s = uid_s.trim();
                    if !uid_s.is_empty() && uid_s.chars().all(|c| c.is_ascii_digit()) {
                        let cand = run_user_dir.join(uid_s);
                        if cand.join("pipewire-0").exists() {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(run_user_dir) {
        let mut uid_dirs: Vec<(u32, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let uid = name.parse::<u32>().ok()?;
                Some((uid, e.path()))
            })
            .collect();
        uid_dirs.sort_by_key(|(uid, _)| *uid);
        for (_, p) in uid_dirs {
            if p.join("pipewire-0").exists() {
                return Some(p);
            }
        }
    }

    None
}

pub fn resolve_pipewire_runtime_dir() -> Option<PathBuf> {
    let pw_env = std::env::var("PIPEWIRE_RUNTIME_DIR").ok();
    let xdg_env = std::env::var("XDG_RUNTIME_DIR").ok();
    resolve_pipewire_runtime_dir_in(
        pw_env.as_deref(),
        xdg_env.as_deref(),
        Path::new("/run/systemd/seats"),
        Path::new("/run/user"),
    )
}

fn is_pipewire_virtual_node(
    node_name: &str,
    description: &str,
    media_role: Option<&str>,
    api_driver: Option<&str>,
    device_path: Option<&str>,
    sysfs_root: &Path,
) -> Option<String> {
    if media_role.is_some_and(|r| r.eq_ignore_ascii_case("Screen")) {
        return Some("PipeWire ScreenCast/portal node".to_string());
    }
    for s in [node_name, description] {
        if camera_pin::is_virtual_camera_name(s) || s.to_ascii_lowercase().contains("virtual") {
            return Some(format!("virtual PipeWire node '{s}'"));
        }
    }
    if let Some(drv) = api_driver
        && (camera_pin::is_virtual_camera_name(drv)
            || drv.to_ascii_lowercase().contains("virtual"))
    {
        return Some(format!("virtual PipeWire driver '{drv}'"));
    }
    if let Some(dev_p) = device_path
        && let Some(dev_name) = Path::new(dev_p).file_name().and_then(|n| n.to_str())
    {
        let dev_link = sysfs_root
            .join("class")
            .join("video4linux")
            .join(dev_name)
            .join("device");
        if let Ok(resolved) = fs::canonicalize(&dev_link)
            && camera_pin::is_virtual_sysfs_path(&resolved, sysfs_root)
        {
            return Some(format!("PipeWire node points to virtual sysfs {}", resolved.display()));
        }
    }
    None
}

pub fn parse_pw_dump_cameras_with_sysfs(
    json_str: &str,
    reject_virtual: bool,
    sysfs_root: &Path,
) -> Result<Vec<PipewireCameraInfo>, CaptureError> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| CaptureError::Backend {
            backend: "pipewire",
            message: format!("invalid pw-dump JSON: {e}"),
        })?;
    let arr = val.as_array().ok_or_else(|| CaptureError::Backend {
        backend: "pipewire",
        message: "pw-dump root is not a JSON array".to_string(),
    })?;

    let mut nodes = Vec::new();
    let mut saw_any_video_source = false;
    let mut first_virtual_reject: Option<(String, String)> = None;

    for item in arr {
        if item.get("type").and_then(|v| v.as_str()) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = item
            .get("info")
            .and_then(|i| i.get("props"))
            .and_then(|p| p.as_object())
        else {
            continue;
        };
        let media_class = props
            .get("media.class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if media_class != "Video/Source" {
            continue;
        }
        saw_any_video_source = true;

        let node_id = item.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let object_serial = props.get("object.serial").and_then(|v| v.as_u64());
        let node_name = props
            .get("node.name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let description = props
            .get("node.description")
            .or_else(|| props.get("node.nick"))
            .and_then(|v| v.as_str())
            .unwrap_or(&node_name)
            .to_string();
        let media_role = props.get("media.role").and_then(|v| v.as_str());
        let api_driver = props
            .get("api.v4l2.cap.driver")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let device_path = props
            .get("api.v4l2.path")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let libcamera_id = props
            .get("api.libcamera.path")
            .or_else(|| props.get("device.name"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let vendor_id = props
            .get("device.vendor.id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim_start_matches("0x").to_ascii_lowercase());
        let product_id = props
            .get("device.product.id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim_start_matches("0x").to_ascii_lowercase());

        if reject_virtual
            && let Some(reason) = is_pipewire_virtual_node(
                &node_name,
                &description,
                media_role,
                api_driver.as_deref(),
                device_path.as_deref(),
                sysfs_root,
            )
        {
            if first_virtual_reject.is_none() {
                first_virtual_reject = Some((
                    if node_name.is_empty() {
                        description.clone()
                    } else {
                        node_name.clone()
                    },
                    reason,
                ));
            }
            continue;
        }

        nodes.push(PipewireCameraInfo {
            node_id,
            object_serial,
            node_name,
            description,
            media_class,
            api_driver,
            device_path,
            libcamera_id,
            vendor_id,
            product_id,
        });
    }

    if nodes.is_empty()
        && saw_any_video_source
        && let Some((dev, reason)) = first_virtual_reject
    {
        if camera_pin::is_loopback_name(&dev) || camera_pin::is_loopback_name(&reason) {
            return Err(CaptureError::Pin(PinError::V4l2LoopbackRejected {
                device: dev,
                driver: reason,
            }));
        }
        return Err(CaptureError::Pin(PinError::VirtualCameraRejected {
            device: dev,
            reason,
        }));
    }

    nodes.sort_by_key(|n| {
        let is_ir = camera_pin::is_ir_or_depth_sensor_name(&n.node_name)
            || camera_pin::is_ir_or_depth_sensor_name(&n.description);
        (is_ir, n.node_id)
    });

    Ok(nodes)
}

pub fn parse_pw_dump_cameras(
    json_str: &str,
    reject_virtual: bool,
) -> Result<Vec<PipewireCameraInfo>, CaptureError> {
    parse_pw_dump_cameras_with_sysfs(json_str, reject_virtual, Path::new("/sys"))
}

pub fn select_pipewire_camera<'a>(
    nodes: &'a [PipewireCameraInfo],
    config: &CameraConfig,
) -> Result<&'a PipewireCameraInfo, CaptureError> {
    let mut filtered: Vec<&PipewireCameraInfo> = nodes.iter().collect();

    if let Some(pin_libcam) = config
        .libcamera_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        filtered.retain(|n| {
            n.libcamera_id.as_deref() == Some(pin_libcam) || n.node_name == pin_libcam
        });
    }

    if let Some(pin_drv) = config
        .driver
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("libcamera"))
    {
        filtered.retain(|n| {
            n.api_driver
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(pin_drv))
        });
    }

    if config.pin_mode == CameraPinMode::Usb
        || (config.pin_mode == CameraPinMode::Auto
            && config.has_explicit_usb_pin
            && !config.has_explicit_platform_pin())
    {
        filtered.retain(|n| {
            n.vendor_id
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case(&config.vendor_id))
                && n.product_id
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(&config.product_id))
        });
    }

        if config.modality == CameraModality::Ir {
            filtered.sort_by_key(|n| {
                let is_ir = camera_pin::is_ir_or_depth_sensor_name(&n.description)
                    || camera_pin::is_ir_or_depth_sensor_name(&n.node_name);
                !is_ir
            });
        }
        filtered
            .into_iter()
            .next()
            .ok_or(CaptureError::Pin(PinError::NoMatchingPlatformDevice))
}

pub fn discover_pipewire_cameras(
    config: &CameraConfig,
) -> Result<(PathBuf, Vec<PipewireCameraInfo>), CaptureError> {
    let runtime_dir = resolve_pipewire_runtime_dir().ok_or_else(|| CaptureError::Backend {
        backend: "pipewire",
        message: "no active PipeWire runtime socket (pipewire-0) found".to_string(),
    })?;
    if !command_in_path("pw-dump") {
        return Err(CaptureError::Backend {
            backend: "pipewire",
            message: "pw-dump is not installed".to_string(),
        });
    }
    let out = Command::new("pw-dump")
        .env("PIPEWIRE_RUNTIME_DIR", &runtime_dir)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .output()
        .map_err(|e| CaptureError::Backend {
            backend: "pipewire",
            message: format!("failed to run pw-dump: {e}"),
        })?;
    if !out.status.success() {
        return Err(CaptureError::Backend {
            backend: "pipewire",
            message: format!(
                "pw-dump failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    let sysfs_root = camera_pin::default_sysfs_root(config);
    let nodes = parse_pw_dump_cameras_with_sysfs(
        &String::from_utf8_lossy(&out.stdout),
        config.reject_v4l2loopback,
        sysfs_root,
    )?;
    Ok((runtime_dir, nodes))
}

pub struct PipewireCamera {
    pub pin_info: PinnedDeviceInfo,
    pub width: u32,
    pub height: u32,
    frame_bytes: usize,
    source: PipeStreamSource,
    pending: Vec<u8>,
    stderr_tail: Option<Arc<Mutex<String>>>,
    sequence: u32,
    closed: bool,
}

impl PipewireCamera {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        if !gst_element_available("pipewiresrc") {
            return Err(CaptureError::Backend {
                backend: "pipewire",
                message: "gst-launch-1.0 pipewiresrc is not available".to_string(),
            });
        }
        let (runtime_dir, nodes) = discover_pipewire_cameras(config)?;
        let selected = select_pipewire_camera(&nodes, config)?;

        let target = selected.target_object();
        let pin_info = PinnedDeviceInfo {
            device_path: PathBuf::from(
                selected
                    .device_path
                    .as_deref()
                    .unwrap_or(&selected.node_name),
            ),
            driver: selected
                .api_driver
                .clone()
                .unwrap_or_else(|| "pipewire".to_string()),
            card: selected.description.clone(),
            bus_info: format!("pipewire:{target}"),
            vendor_id: selected.vendor_id.clone().unwrap_or_default(),
            product_id: selected.product_id.clone().unwrap_or_default(),
            serial: None,
            capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
        };

        let caps_str = format!(
            "video/x-raw,format=RGB,width={},height={}",
            config.width, config.height
        );
        let mut child = Command::new("gst-launch-1.0")
            .env("PIPEWIRE_RUNTIME_DIR", &runtime_dir)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .args([
                "-q",
                "pipewiresrc",
                &format!("target-object={target}"),
                "!",
                "videoconvert",
                "!",
                "videoscale",
                "!",
                &caps_str,
                "!",
                "fdsink",
                "fd=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| CaptureError::Backend {
                backend: "pipewire",
                message: format!("failed to spawn gst-launch-1.0 pipewiresrc: {e}"),
            })?;

        let stdout = child.stdout.take().ok_or_else(|| CaptureError::Backend {
            backend: "pipewire",
            message: "gst-launch-1.0 stdout missing".to_string(),
        })?;
        let stderr_tail = child.stderr.take().map(spawn_bounded_stderr_drain);
        let read_fd = OwnedFd::from(stdout);
        let frame_bytes = (config.width as usize) * (config.height as usize) * 3;

        Ok(Self {
            pin_info,
            width: config.width,
            height: config.height,
            frame_bytes,
            source: PipeStreamSource::Fd {
                read_fd: Some(read_fd),
                child: Some(child),
            },
            pending: Vec::with_capacity(frame_bytes),
            stderr_tail,
            sequence: 0,
            closed: false,
        })
    }

    #[cfg(any(test, feature = "test-camera"))]
    pub fn open_with_mock_stream<R: Read + Send + 'static>(
        pin_info: PinnedDeviceInfo,
        width: u32,
        height: u32,
        reader: R,
    ) -> Self {
        let frame_bytes = (width as usize) * (height as usize) * 3;
        Self {
            pin_info,
            width,
            height,
            frame_bytes,
            source: PipeStreamSource::Mock(Box::new(reader)),
            pending: Vec::with_capacity(frame_bytes),
            stderr_tail: None,
            sequence: 0,
            closed: false,
        }
    }

    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        if self.closed {
            return Err(CaptureError::Closed);
        }
        self.source.drain_available(&mut self.pending, self.frame_bytes)
    }

    pub fn next_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        if self.closed {
            return Err(CaptureError::Closed);
        }
        let rgb = self.source.read_exact_with_timeout(
            &mut self.pending,
            self.frame_bytes,
            timeout_ms,
            "pipewire",
            self.stderr_tail.as_ref(),
        )?;
        let seq = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        Ok(CapturedFrame {
            rgb,
            width: self.width,
            height: self.height,
            timestamp_mono_ns: monotonic_ns(),
            sequence: seq,
            modality: FrameModality::Rgb,
        })
    }

    pub fn next_latest_frame_counted(
        &mut self,
        timeout_ms: i32,
    ) -> Result<(CapturedFrame, usize), CaptureError> {
        let dropped = self.drain_stale()?;
        let frame = self.next_frame(timeout_ms)?;
        Ok((frame, dropped))
    }

    pub fn close(mut self) {
        self.closed = true;
        self.source.close();
    }
}

impl Drop for PipewireCamera {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            self.source.close();
        }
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
        #[serde(default)]
        modality: Option<String>,
        #[serde(default)]
        ir_available: Option<bool>,
        #[serde(default)]
        rgb_fallback_frames: Vec<String>,
    }

    pub fn replay_manifest_ir_available(seq_dir: &Path) -> bool {
        let manifest_path = seq_dir.join("manifest.json");
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            return false;
        };
        let Ok(manifest) = serde_json::from_str::<ReplayManifest>(&raw) else {
            return false;
        };
        if let Some(avail) = manifest.ir_available {
            return avail;
        }
        matches!(
            manifest
                .modality
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("ir") | Some("ir_gray8") | Some("ir_gray16") | Some("grey") | Some("y16")
        )
    }

    pub struct ReplayCamera {
        frame_paths: Vec<PathBuf>,
        timestamps_ms: Vec<u64>,
        frame_interval_ms: Option<u64>,
        pace_realtime: bool,
        open_mono_ns: u64,
        cursor: usize,
        closed: bool,
        modality: FrameModality,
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
                        .is_some_and(camera_pin::is_virtual_camera_name))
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
                capabilities: V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING,
            };

            if let Some(sysfs_root) = mock_sysfs {
                if config.pin_mode == CameraPinMode::Platform || config.has_explicit_platform_pin() {
                    let plat = camera_pin::verify_sysfs_platform_pin(
                        dev_name,
                        config.driver.as_deref(),
                        config.sysfs_path.as_deref(),
                        config.reject_v4l2loopback,
                        &sysfs_root,
                    )?;
                    pin_info.driver = plat.driver;
                    pin_info.vendor_id = plat.vendor_id.unwrap_or_default();
                    pin_info.product_id = plat.product_id.unwrap_or_default();
                    pin_info.serial = plat.serial;
                } else {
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
                }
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

            let manifest_modality = match manifest
                .modality
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("ir") | Some("ir_gray8") | Some("grey") => FrameModality::IrGray8,
                Some("ir_gray16") | Some("y16") => FrameModality::IrGray16,
                _ => FrameModality::Rgb,
            };

            let (use_rgb_fallback, modality) =
                if config.modality == CameraModality::Rgb && manifest_modality.is_ir() {
                    (!manifest.rgb_fallback_frames.is_empty(), FrameModality::Rgb)
                } else {
                    (false, manifest_modality)
                };

            let frame_paths: Vec<PathBuf> = if use_rgb_fallback {
                manifest
                    .rgb_fallback_frames
                    .iter()
                    .map(|f| seq_dir.join(f))
                    .collect()
            } else if !manifest.frames.is_empty() {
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
                modality,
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
                modality: self.modality,
            })
        }

        pub fn is_ir(&self) -> bool {
            self.modality.is_ir()
        }

        pub fn close(mut self) {
            self.closed = true;
        }
    }
}

#[cfg(feature = "test-camera")]
pub use replay::ReplayCamera;

pub fn is_fail_closed_pin_error(err: &CaptureError) -> bool {
    matches!(
        err,
        CaptureError::Pin(
            PinError::V4l2LoopbackRejected { .. }
                | PinError::VirtualCameraRejected { .. }
                | PinError::UsbMismatch { .. }
                | PinError::SerialMismatch { .. }
                | PinError::DriverMismatch { .. }
                | PinError::PlatformMismatch { .. }
        )
    )
}

/// Fast, non-blocking check for whether a usable physical IR camera sensor is present
/// (inspecting replay manifest in `test-camera` mode, V4L2 sysfs/formats, and libcamera
/// on platform/MIPI systems). Never blocks or errors if no camera is attached.
pub fn detect_ir_camera_available_with_sysfs(config: &CameraConfig, sysfs_root: &Path) -> bool {
    #[cfg(feature = "test-camera")]
    if let Some(seq_dir) = config.test_sequence_dir.as_deref() {
        return replay::replay_manifest_ir_available(seq_dir);
    }

    if camera_pin::has_ir_camera_in_sysfs(sysfs_root, config.reject_v4l2loopback) {
        return true;
    }

    let check_libcamera = config.backend == CameraBackend::Libcamera
        || (config.backend == CameraBackend::Auto
            && sysfs_root == Path::new("/sys")
            && camera_pin::has_platform_camera_in_sysfs(sysfs_root, config.reject_v4l2loopback));
    if check_libcamera {
        let mut probe_cfg = config.clone();
        probe_cfg.libcamera_id = None;
        probe_cfg.modality = CameraModality::Ir;
        if let Ok(cams) = discover_libcamera_cameras(&probe_cfg)
            && cams.iter().any(|c| {
                camera_pin::is_ir_or_depth_sensor_name(&c.model)
                    || camera_pin::is_ir_or_depth_sensor_name(&c.id)
            })
        {
            return true;
        }
    }

    false
}

pub fn detect_ir_camera_available(config: &CameraConfig) -> bool {
    let sysfs_root = camera_pin::default_sysfs_root(config);
    detect_ir_camera_available_with_sysfs(config, sysfs_root)
}

/// Builds an IR-targeted `CameraConfig` from a base `Auto` config, discovering a companion
/// physical IR V4L2 node if `config.device` points to the RGB node on a dual RGB+IR laptop.
pub fn camera_config_for_auto_ir_probe(config: &CameraConfig) -> CameraConfig {
    let mut ir_cfg = config.clone();
    ir_cfg.modality = CameraModality::Ir;

    #[cfg(feature = "test-camera")]
    if ir_cfg.test_sequence_dir.is_some() {
        return ir_cfg;
    }

    let sysfs_root = camera_pin::default_sysfs_root(config);
    let probe_ioctl = sysfs_root == Path::new("/sys");

    let explicit_dev_is_ir = ir_cfg
        .device
        .as_deref()
        .and_then(|d| Path::new(d).file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|dev_name| camera_pin::is_sysfs_video_node_ir(dev_name, sysfs_root, probe_ioctl));

    if !explicit_dev_is_ir {
        let pref_vid = if config.has_explicit_usb_pin {
            Some(config.vendor_id.as_str())
        } else {
            None
        };
        let pref_pid = if config.has_explicit_usb_pin {
            Some(config.product_id.as_str())
        } else {
            None
        };
        if let Some(ir_dev) = camera_pin::find_ir_video_device_in_sysfs(
            sysfs_root,
            pref_vid,
            pref_pid,
            config.reject_v4l2loopback,
        ) {
            let ir_dev_name = ir_dev
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("video0");
            if let Ok(plat) = camera_pin::verify_sysfs_platform_pin(
                ir_dev_name,
                None,
                None,
                config.reject_v4l2loopback,
                sysfs_root,
            ) {
                ir_cfg.device = Some(ir_dev.display().to_string());
                if plat.is_usb {
                    if let (Some(v), Some(p)) = (plat.vendor_id, plat.product_id) {
                        ir_cfg.vendor_id = v;
                        ir_cfg.product_id = p;
                        ir_cfg.serial = plat.serial;
                        ir_cfg.has_explicit_usb_pin = true;
                        ir_cfg.pin_mode = CameraPinMode::Usb;
                    }
                } else {
                    ir_cfg.pin_mode = CameraPinMode::Platform;
                    ir_cfg.driver = Some(plat.driver);
                    ir_cfg.sysfs_path = Some(plat.sysfs_path);
                    ir_cfg.has_explicit_usb_pin = false;
                }
            }
        }
    }

    if let Some(ref lc_id) = ir_cfg.libcamera_id
        && !camera_pin::is_ir_or_depth_sensor_name(lc_id)
    {
        ir_cfg.libcamera_id = None;
    }

    ir_cfg
}

/// Returns true when a platform camera should try `V4l2Camera` before `LibcameraCamera`
/// in `backend = "auto"` mode (e.g. Apple Silicon `apple-isp`, whose coprocessor firmware
/// runs the ISP and exposes ready-to-stream NV12 directly over V4L2).
pub fn should_prefer_v4l2_in_platform_chain(config: &CameraConfig, sysfs_root: &Path) -> bool {
    if config.backend == CameraBackend::Libcamera {
        return false;
    }
    if config
        .libcamera_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return false;
    }
    if let Some(drv) = config.driver.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return camera_pin::is_direct_v4l2_platform_driver(drv);
    }
    if let Some(dev_str) = config.device.as_deref().filter(|d| !d.trim().is_empty()) {
        let dev_name = Path::new(dev_str)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("video0");
        if let Ok(info) = camera_pin::verify_sysfs_platform_pin(
            dev_name,
            None,
            None,
            config.reject_v4l2loopback,
            sysfs_root,
        ) {
            return camera_pin::is_direct_v4l2_platform_driver(&info.driver);
        }
    }
    if let Ok(names) = camera_pin::scan_sysfs_video_nodes(sysfs_root) {
        let mut has_direct = false;
        let mut has_other_platform = false;
        for name in names {
            if let Ok(info) = camera_pin::verify_sysfs_platform_pin(
                &name,
                None,
                None,
                config.reject_v4l2loopback,
                sysfs_root,
            ) && !info.is_usb
            {
                if camera_pin::is_direct_v4l2_platform_driver(&info.driver) {
                    has_direct = true;
                } else {
                    has_other_platform = true;
                }
            }
        }
        return has_direct && !has_other_platform;
    }
    false
}

fn open_platform_fallback_chain(config: &CameraConfig) -> Result<CameraSession, CaptureError> {
    let sysfs_root = camera_pin::default_sysfs_root(config);
    let mut errors: Vec<String> = Vec::new();
    if should_prefer_v4l2_in_platform_chain(config, sysfs_root) {
        match V4l2Camera::open(config) {
            Ok(c) => return Ok(CameraSession::V4l2(c)),
            Err(e) if is_fail_closed_pin_error(&e) => return Err(e),
            Err(e) => errors.push(format!("v4l2: {e}")),
        }
        match LibcameraCamera::open(config) {
            Ok(c) => return Ok(CameraSession::Libcamera(c)),
            Err(e) if is_fail_closed_pin_error(&e) => return Err(e),
            Err(e) => errors.push(format!("libcamera: {e}")),
        }
    } else {
        match LibcameraCamera::open(config) {
            Ok(c) => return Ok(CameraSession::Libcamera(c)),
            Err(e) if is_fail_closed_pin_error(&e) => return Err(e),
            Err(e) => errors.push(format!("libcamera: {e}")),
        }
        match V4l2Camera::open(config) {
            Ok(c) => return Ok(CameraSession::V4l2(c)),
            Err(e) if is_fail_closed_pin_error(&e) => return Err(e),
            Err(e) => errors.push(format!("v4l2: {e}")),
        }
    }
    // PipeWire requires a user session socket under /run/user/<uid>/pipewire-0, which is hidden
    // under mirud.service's ProtectHome=true sandbox; report all prior failures rather than letting
    // PipeWire's missing-socket error hide the actual libcamera/v4l2 cause.
    match PipewireCamera::open(config) {
        Ok(c) => Ok(CameraSession::Pipewire(c)),
        Err(e) if is_fail_closed_pin_error(&e) => Err(e),
        Err(e) => {
            errors.push(format!("pipewire: {e}"));
            Err(CaptureError::Backend {
                backend: "auto",
                message: format!(
                    "all platform camera backends failed ({})",
                    errors.join("; ")
                ),
            })
        }
    }
}

/// Determines whether `CameraBackend::Auto` should dispatch to the platform backend fallback chain
/// (`LibcameraCamera` -> `V4l2Camera` -> `PipewireCamera`) rather than opening `V4l2Camera` directly.
pub fn should_try_platform_backend_for_auto_device(
    config: &CameraConfig,
    sysfs_root: &Path,
) -> bool {
    if config.backend != CameraBackend::Auto {
        return matches!(
            config.backend,
            CameraBackend::Libcamera | CameraBackend::Pipewire
        );
    }

    let has_platform = config.has_explicit_platform_pin();
    if config.pin_mode == CameraPinMode::Usb
        || (config.pin_mode == CameraPinMode::Auto && config.has_explicit_usb_pin && !has_platform)
    {
        return false;
    }

    if config.pin_mode == CameraPinMode::Platform || has_platform {
        return true;
    }

    if let Some(dev_str) = config.device.as_deref().filter(|d| !d.trim().is_empty()) {
        let dev_name = Path::new(dev_str)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("video0");
        let sys_v4l = sysfs_root.join("class").join("video4linux").join(dev_name);
        if sys_v4l.exists() {
            return match camera_pin::verify_sysfs_platform_pin(
                dev_name,
                None,
                None,
                config.reject_v4l2loopback,
                sysfs_root,
            ) {
                Ok(info) => !info.is_usb,
                // Virtual/loopback/unrecognized devices must fail closed via V4l2Camera::open.
                Err(_) => false,
            };
        }
        let plat_present =
            camera_pin::has_platform_camera_in_sysfs(sysfs_root, config.reject_v4l2loopback);
        if plat_present {
            return true;
        }
        let usb_present =
            camera_pin::has_uvcvideo_device_in_sysfs(sysfs_root, config.reject_v4l2loopback);
        if usb_present {
            return false;
        }
        return cfg!(target_arch = "aarch64");
    }

    let usb_present =
        camera_pin::has_uvcvideo_device_in_sysfs(sysfs_root, config.reject_v4l2loopback);
    let plat_present =
        camera_pin::has_platform_camera_in_sysfs(sysfs_root, config.reject_v4l2loopback);

    #[cfg(not(target_arch = "aarch64"))]
    {
        !usb_present && plat_present
    }
    #[cfg(target_arch = "aarch64")]
    {
        plat_present || !usb_present
    }
}

/// Unified camera session supporting V4L2, libcamera, PipeWire, and `#[cfg(feature = "test-camera")]` replay.
pub enum CameraSession {
    V4l2(V4l2Camera),
    Libcamera(LibcameraCamera),
    Pipewire(PipewireCamera),
    #[cfg(feature = "test-camera")]
    Replay(ReplayCamera),
}

impl CameraSession {
    pub fn open(config: &CameraConfig) -> Result<Self, CaptureError> {
        #[cfg(feature = "test-camera")]
        if let Some(seq_dir) = config.test_sequence_dir.as_deref() {
            return Ok(Self::Replay(ReplayCamera::open(config, seq_dir)?));
        }

        match config.backend {
            CameraBackend::V4l2 => Ok(Self::V4l2(V4l2Camera::open(config)?)),
            CameraBackend::Libcamera => Ok(Self::Libcamera(LibcameraCamera::open(config)?)),
            CameraBackend::Pipewire => Ok(Self::Pipewire(PipewireCamera::open(config)?)),
            CameraBackend::Auto => {
                let sysfs_root = camera_pin::default_sysfs_root(config);
                if should_try_platform_backend_for_auto_device(config, sysfs_root) {
                    return open_platform_fallback_chain(config);
                }

                // If no USB/virtual device matched on sysfs and no explicit USB pin was given,
                // allow libcamera/platform discovery if sysfs had no video* node (e.g., PipeWire/libcamera only)
                // provided config.device wasn't pointing to a virtual or uvcvideo node.
                let has_platform = config.has_explicit_platform_pin();
                let usb_forced = config.pin_mode == CameraPinMode::Usb
                    || (config.pin_mode == CameraPinMode::Auto
                        && config.has_explicit_usb_pin
                        && !has_platform);
                if !usb_forced
                    && !camera_pin::has_uvcvideo_device_in_sysfs(
                        sysfs_root,
                        config.reject_v4l2loopback,
                    )
                {
                    let dev_blocks_fallback = config
                        .device
                        .as_deref()
                        .filter(|d| !d.trim().is_empty())
                        .is_some_and(|dev_str| {
                            let dev_name = Path::new(dev_str)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("video0");
                            sysfs_root
                                .join("class")
                                .join("video4linux")
                                .join(dev_name)
                                .exists()
                        });
                    if !dev_blocks_fallback
                        && discover_libcamera_cameras(config).is_ok_and(|c| !c.is_empty())
                    {
                        return open_platform_fallback_chain(config);
                    }
                }

                Ok(Self::V4l2(V4l2Camera::open(config)?))
            }
        }
    }

    pub fn pin_info(&self) -> &PinnedDeviceInfo {
        match self {
            Self::V4l2(c) => &c.pin_info,
            Self::Libcamera(c) => &c.pin_info,
            Self::Pipewire(c) => &c.pin_info,
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => &c.pin_info,
        }
    }

    pub fn is_ir(&self) -> bool {
        match self {
            Self::V4l2(c) => c.frame_modality.is_ir(),
            Self::Libcamera(c) => frame_modality_for_cam_format(&c.format.pixelformat).is_ir(),
            Self::Pipewire(_) => false,
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.is_ir(),
        }
    }

    pub fn drain_stale(&mut self) -> Result<usize, CaptureError> {
        match self {
            Self::V4l2(c) => c.drain_stale(),
            Self::Libcamera(c) => c.drain_stale(),
            Self::Pipewire(c) => c.drain_stale(),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.drain_stale(),
        }
    }

    pub fn next_frame(&mut self, timeout_ms: i32) -> Result<CapturedFrame, CaptureError> {
        match self {
            Self::V4l2(c) => c.next_frame(timeout_ms),
            Self::Libcamera(c) => c.next_frame(timeout_ms),
            Self::Pipewire(c) => c.next_frame(timeout_ms),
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
            Self::Libcamera(c) => c.next_latest_frame_counted(timeout_ms),
            Self::Pipewire(c) => c.next_latest_frame_counted(timeout_ms),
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
            Self::Libcamera(c) => c.close(),
            Self::Pipewire(c) => c.close(),
            #[cfg(feature = "test-camera")]
            Self::Replay(c) => c.close(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn auto_device_dispatch_handles_virtual_uvc_platform_and_absent_nodes() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();

        let mut cfg = CameraConfig {
            device: Some("/dev/video0".to_string()),
            ..Default::default()
        };

        // 1. Absent video0 & empty sysfs -> true on aarch64, false on x86_64
        assert_eq!(
            should_try_platform_backend_for_auto_device(&cfg, sysfs),
            cfg!(target_arch = "aarch64")
        );

        // 2. Absent video0, but video1 is qcom-camss platform node -> true on all arches
        let camss_dev = sysfs.join("devices/platform/soc/acb3000.isp");
        fs::create_dir_all(&camss_dev).unwrap();
        fs::write(camss_dev.join("uevent"), "DRIVER=qcom-camss\n").unwrap();
        let v1_dir = sysfs.join("class/video4linux/video1");
        fs::create_dir_all(&v1_dir).unwrap();
        std::os::unix::fs::symlink(&camss_dev, v1_dir.join("device")).unwrap();
        assert!(should_try_platform_backend_for_auto_device(&cfg, sysfs));

        // 3. video0 is virtual (/sys/devices/virtual) -> MUST return false (fail closed via V4L2)
        let virt_dev = sysfs.join("devices/virtual/video4linux/video0");
        fs::create_dir_all(&virt_dev).unwrap();
        fs::write(virt_dev.join("uevent"), "DRIVER=v4l2loopback\n").unwrap();
        let v0_dir = sysfs.join("class/video4linux/video0");
        fs::create_dir_all(&v0_dir).unwrap();
        std::os::unix::fs::symlink(&virt_dev, v0_dir.join("device")).unwrap();
        assert!(!should_try_platform_backend_for_auto_device(&cfg, sysfs));

        // 4. video0 is uvcvideo -> MUST return false (preserve strict USB pinning)
        fs::remove_file(v0_dir.join("device")).unwrap();
        let usb_dev = sysfs.join("devices/usb1/1-1/1-1:1.0");
        fs::create_dir_all(&usb_dev).unwrap();
        fs::write(usb_dev.join("uevent"), "DRIVER=uvcvideo\n").unwrap();
        std::os::unix::fs::symlink(&usb_dev, v0_dir.join("device")).unwrap();
        assert!(!should_try_platform_backend_for_auto_device(&cfg, sysfs));

        // 5. video0 is qcom-camss -> MUST return true (prefer LibcameraCamera SoftISP chain)
        fs::remove_file(v0_dir.join("device")).unwrap();
        std::os::unix::fs::symlink(&camss_dev, v0_dir.join("device")).unwrap();
        assert!(should_try_platform_backend_for_auto_device(&cfg, sysfs));

        // 6. Explicit USB pin overrides qcom-camss -> MUST return false (fail closed)
        cfg.has_explicit_usb_pin = true;
        assert!(!should_try_platform_backend_for_auto_device(&cfg, sysfs));
    }

    #[test]
    fn cam_cli_format_waiter_waits_for_all_streams_before_eof_abort() {
        // stdout closes immediately with 0 bytes, while stderr sends negotiated format after 30ms.
        let (out_read, out_write) = UnixStream::pair().unwrap();
        drop(out_write);
        let (err_read, mut err_write) = UnixStream::pair().unwrap();

        let writer_handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let _ = err_write.write_all(b"stream0: 640x480-NV12\nstride: 640\n");
            let _ = err_write.flush();
        });

        let fmt = wait_for_cam_negotiated_format(
            Some(Box::new(out_read)),
            Some(Box::new(err_read)),
            Duration::from_secs(2),
        )
        .expect("should receive format from stderr after stdout EOF");
        writer_handle.join().unwrap();

        assert_eq!(fmt.width, 640);
        assert_eq!(fmt.height, 480);
        assert_eq!(fmt.pixelformat, "NV12");
        assert_eq!(fmt.stride, Some(640));

        // Both streams closing without reporting a format fails immediately (not after timeout).
        let (r1, w1) = UnixStream::pair().unwrap();
        let (r2, w2) = UnixStream::pair().unwrap();
        drop(w1);
        drop(w2);
        let t0 = Instant::now();
        let err = wait_for_cam_negotiated_format(
            Some(Box::new(r1)),
            Some(Box::new(r2)),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(matches!(err, CaptureError::Backend { backend: "libcamera", .. }));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
