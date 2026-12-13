/* rdp/ffmpeg.rs
 *
 * Copyright 2026 Florian Richter
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! H.264 decoding with FFmpeg's libavcodec, loaded at runtime.
//!
//! Nothing is linked at build time: without FFmpeg, or with an FFmpeg that
//! cannot decode H.264, creating the decoder fails and the session goes on
//! without H.264. In the Flatpak, the runtime's codecs-extra extension
//! provides a libavcodec with an H.264 decoder.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;
use std::{ptr, slice};

use ironrdp_egfx::decode::{
    DecodedFrame, DecoderError, DecoderResult, H264Decoder, Yuv420Frame, YuvMatrix,
};
use ironrdp_egfx::pdu::{avc_to_annex_b_into, is_avc_format};
use libloading::Library;
use tracing::debug;

/// Shared objects of the libavcodec major versions the decoder supports,
/// newest first.
///
/// INVARIANT: the leading fields of `AVPacket` and `AVFrame` in these
/// versions match [`PacketHead`] and [`FrameHead`].
const LIBRARIES: [(&str, c_uint); 5] = [
    ("libavcodec.so.62", 62),
    ("libavcodec.so.61", 61),
    ("libavcodec.so.60", 60),
    ("libavcodec.so.59", 59),
    ("libavcodec.so.58", 58),
];

/// Zeroed bytes libavcodec may read past the end of its input
/// (`AV_INPUT_BUFFER_PADDING_SIZE`).
const INPUT_PADDING: usize = 64;

/// `AV_CODEC_ID_H264`, part of libavcodec's ABI and the same in every
/// supported version.
const CODEC_ID_H264: c_int = 27;

/// `AVERROR(EAGAIN)`: the decoder has no picture for the input so far.
const AVERROR_EAGAIN: c_int = -11;

/// `AV_PIX_FMT_YUV420P`.
const PIX_FMT_YUV420P: c_int = 0;
/// `AV_PIX_FMT_YUVJ420P`, the same planes marked as full range.
const PIX_FMT_YUVJ420P: c_int = 12;

/// Options set on the decoder before it is opened.
///
/// - Low delay makes each picture come out for the packet that carries it,
///   as [`H264Decoder`] requires, since RDP streams have no B-frames to
///   reorder.
/// - Frame threading would hold pictures back by one frame per thread, so
///   only slices are decoded in parallel.
/// - Without cropping, pictures stay padded to whole macroblocks like those
///   of IronRDP's other decoders.
const OPTIONS: [(&CStr, &CStr); 4] = [
    (c"flags", c"+low_delay"),
    (c"thread_type", c"slice"),
    (c"threads", c"auto"),
    (c"apply_cropping", c"0"),
];

/// The leading fields of `AVPacket`.
#[repr(C)]
struct PacketHead {
    _buf: *mut c_void,
    _pts: i64,
    _dts: i64,
    data: *mut u8,
    size: c_int,
}

/// The leading fields of `AVFrame`.
#[repr(C)]
struct FrameHead {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    _extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    _nb_samples: c_int,
    format: c_int,
}

/// `AVCodec`, `AVCodecContext` and `AVDictionary`, only handled by pointer.
type Opaque = c_void;

/// The libavcodec and libavutil functions the decoder calls.
struct Api {
    find_decoder: unsafe extern "C" fn(c_int) -> *const Opaque,
    alloc_context3: unsafe extern "C" fn(*const Opaque) -> *mut Opaque,
    open2: unsafe extern "C" fn(*mut Opaque, *const Opaque, *mut *mut Opaque) -> c_int,
    free_context: unsafe extern "C" fn(*mut *mut Opaque),
    send_packet: unsafe extern "C" fn(*mut Opaque, *const PacketHead) -> c_int,
    receive_frame: unsafe extern "C" fn(*mut Opaque, *mut FrameHead) -> c_int,
    flush_buffers: unsafe extern "C" fn(*mut Opaque),
    packet_alloc: unsafe extern "C" fn() -> *mut PacketHead,
    packet_free: unsafe extern "C" fn(*mut *mut PacketHead),
    frame_alloc: unsafe extern "C" fn() -> *mut FrameHead,
    frame_free: unsafe extern "C" fn(*mut *mut FrameHead),
    frame_unref: unsafe extern "C" fn(*mut FrameHead),
    opt_set: unsafe extern "C" fn(*mut Opaque, *const c_char, *const c_char, c_int) -> c_int,
    /// Keeps the functions above loaded.
    _library: Library,
}

impl Api {
    /// The libavcodec functions, loaded on first use and kept loaded for the
    /// rest of the run, so decoders do not load and unload the library and
    /// its many dependencies each time.
    ///
    /// A failure is not kept: callers check for FFmpeg once and stop asking.
    fn get() -> DecoderResult<&'static Self> {
        static API: OnceLock<Api> = OnceLock::new();
        if let Some(api) = API.get() {
            return Ok(api);
        }
        let api = Self::load()?;
        // A thread that loaded it at the same time may have stored its own;
        // dropping this one leaves the library loaded through the other.
        Ok(API.get_or_init(|| api))
    }

    /// Loads the newest supported libavcodec on the library search path.
    fn load() -> DecoderResult<Self> {
        for (name, major) in LIBRARIES {
            // SAFETY: loading libavcodec runs only its own initializers,
            // which have no preconditions.
            match unsafe { Library::new(name) } {
                Ok(library) => return Self::resolve(library, major),
                Err(error) => debug!(%error, name, "Could not load libavcodec"),
            }
        }
        Err(DecoderError::msg("no supported libavcodec found"))
    }

    fn resolve(library: Library, major: c_uint) -> DecoderResult<Self> {
        // SAFETY: `avcodec_version` has this type in every libavcodec.
        let version: unsafe extern "C" fn() -> c_uint =
            unsafe { symbol(&library, b"avcodec_version\0")? };
        // SAFETY: `avcodec_version` has no preconditions.
        let version = unsafe { version() };
        // The structure layouts this decoder assumes hold only for the major
        // version the library was chosen for.
        if version >> 16 != major {
            return Err(DecoderError::msg(format!(
                "libavcodec.so.{major} reports major version {}",
                version >> 16
            )));
        }
        // libavutil's functions resolve through libavcodec, which links
        // against it.
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: in libavcodec and libavutil 58 to 62, the function
                // has the type of the field it is assigned to, with `AVPacket`
                // and `AVFrame` declared by their leading fields, and the field
                // is dropped together with the library.
                unsafe { symbol(&library, concat!($name, "\0").as_bytes())? }
            };
        }
        Ok(Self {
            find_decoder: function!("avcodec_find_decoder"),
            alloc_context3: function!("avcodec_alloc_context3"),
            open2: function!("avcodec_open2"),
            free_context: function!("avcodec_free_context"),
            send_packet: function!("avcodec_send_packet"),
            receive_frame: function!("avcodec_receive_frame"),
            flush_buffers: function!("avcodec_flush_buffers"),
            packet_alloc: function!("av_packet_alloc"),
            packet_free: function!("av_packet_free"),
            frame_alloc: function!("av_frame_alloc"),
            frame_free: function!("av_frame_free"),
            frame_unref: function!("av_frame_unref"),
            opt_set: function!("av_opt_set"),
            _library: library,
        })
    }
}

/// Looks up the function `name`, a NUL-terminated symbol name.
///
/// # Safety
///
/// `T` must be the type of that function, and the result must not be called
/// after `library` is dropped.
unsafe fn symbol<T: Copy>(library: &Library, name: &[u8]) -> DecoderResult<T> {
    // SAFETY: the caller guarantees that `T` is the function's type.
    let symbol = unsafe { library.get::<T>(name) }
        .map_err(|error| DecoderError::new("missing libavcodec function", error))?;
    Ok(*symbol)
}

/// H.264 decoder backed by FFmpeg's libavcodec, loaded at runtime.
///
/// [`H264Decoder::decode`] converts pictures with the matrix given at
/// creation, and [`H264Decoder::decode_yuv420`] returns their planes.
pub struct FfmpegH264Decoder {
    /// INVARIANT: the three pointers below are owned by this decoder and
    /// freed only on drop; each is null only while [`FfmpegH264Decoder::new`]
    /// has not finished creating it.
    context: *mut Opaque,
    packet: *mut PacketHead,
    frame: *mut FrameHead,
    /// Annex B input followed by [`INPUT_PADDING`] zeroed bytes.
    input: Vec<u8>,
    matrix: YuvMatrix,
    api: &'static Api,
}

// SAFETY: the decoder owns its libavcodec objects and uses them only through
// `&mut self`, and libavcodec allows a context to be used from any thread as
// long as calls do not overlap.
unsafe impl Send for FfmpegH264Decoder {}

impl FfmpegH264Decoder {
    /// Creates a decoder converting pictures with `matrix`.
    ///
    /// Fails when no supported libavcodec is installed or it cannot decode
    /// H.264.
    pub fn new(matrix: YuvMatrix) -> DecoderResult<Self> {
        let api = Api::get()?;
        // Any H.264 decoder will do: builds without FFmpeg's own, for patent
        // reasons, may decode through a wrapped library such as OpenH264
        // instead, and FFmpeg prefers its own decoder when it has several.
        // SAFETY: looking up a decoder has no preconditions.
        let codec = unsafe { (api.find_decoder)(CODEC_ID_H264) };
        if codec.is_null() {
            return Err(DecoderError::msg("libavcodec has no H.264 decoder"));
        }
        let mut decoder = Self {
            context: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            input: Vec::new(),
            matrix,
            api,
        };
        // SAFETY: `codec` is a decoder returned by libavcodec.
        decoder.context = unsafe { (decoder.api.alloc_context3)(codec) };
        // SAFETY: allocating has no preconditions.
        decoder.packet = unsafe { (decoder.api.packet_alloc)() };
        // SAFETY: allocating has no preconditions.
        decoder.frame = unsafe { (decoder.api.frame_alloc)() };
        if decoder.context.is_null() || decoder.packet.is_null() || decoder.frame.is_null() {
            return Err(DecoderError::msg(
                "failed to allocate the libavcodec decoder",
            ));
        }
        for (name, value) in OPTIONS {
            // SAFETY: the context is valid and not yet opened, and both
            // strings are NUL-terminated.
            let result =
                unsafe { (decoder.api.opt_set)(decoder.context, name.as_ptr(), value.as_ptr(), 0) };
            if result < 0 {
                return Err(DecoderError::msg(format!(
                    "libavcodec rejected the option {} (error {result})",
                    name.to_string_lossy()
                )));
            }
        }
        // SAFETY: the context was allocated for `codec`, and no options
        // dictionary is passed.
        let result = unsafe { (decoder.api.open2)(decoder.context, codec, ptr::null_mut()) };
        if result < 0 {
            return Err(DecoderError::msg(format!(
                "failed to open the libavcodec H.264 decoder (error {result})"
            )));
        }
        Ok(decoder)
    }

    /// Decodes `data`, an Annex B byte stream or AVC-format NAL units, and
    /// returns its picture's planes.
    fn decode_planes(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        if is_avc_format(data) {
            avc_to_annex_b_into(data, &mut self.input);
        } else {
            self.input.clear();
            self.input.extend_from_slice(data);
        }
        let size = c_int::try_from(self.input.len())
            .map_err(|_| DecoderError::msg("H.264 data too large"))?;
        self.input.resize(self.input.len() + INPUT_PADDING, 0);

        // The packet has no reference-counted buffer, so libavcodec copies the
        // data on sending and keeps no pointer to it.
        // SAFETY: the packet is a valid `AVPacket`.
        unsafe { (*self.packet).data = self.input.as_mut_ptr() };
        // SAFETY: the packet is a valid `AVPacket`.
        unsafe { (*self.packet).size = size };
        // SAFETY: the context is open, and the packet points to `size` bytes
        // followed by the padding libavcodec may read.
        let result = unsafe { (self.api.send_packet)(self.context, self.packet) };
        // SAFETY: the packet is a valid `AVPacket`.
        unsafe { (*self.packet).data = ptr::null_mut() };
        // SAFETY: the packet is a valid `AVPacket`.
        unsafe { (*self.packet).size = 0 };
        if result < 0 {
            return Err(DecoderError::msg(format!(
                "libavcodec rejected the H.264 data (error {result})"
            )));
        }

        // SAFETY: the context is open, and the frame is a valid `AVFrame`
        // without a picture.
        let result = unsafe { (self.api.receive_frame)(self.context, self.frame) };
        if result == AVERROR_EAGAIN {
            return Err(DecoderError::msg("libavcodec returned no picture"));
        }
        if result < 0 {
            return Err(DecoderError::msg(format!(
                "failed to decode the H.264 picture (error {result})"
            )));
        }
        let planes = self.copy_planes();
        // SAFETY: the frame is valid, and nothing borrows its planes any more.
        unsafe { (self.api.frame_unref)(self.frame) };
        planes
    }

    /// Copies the planes of the picture the frame holds.
    fn copy_planes(&self) -> DecoderResult<Yuv420Frame> {
        // SAFETY: the frame is a valid `AVFrame` holding a picture.
        let frame = unsafe { &*self.frame };
        if frame.format != PIX_FMT_YUV420P && frame.format != PIX_FMT_YUVJ420P {
            return Err(DecoderError::msg(format!(
                "unsupported libavcodec pixel format {}",
                frame.format
            )));
        }
        let (Ok(width), Ok(height)) = (u16::try_from(frame.width), u16::try_from(frame.height))
        else {
            return Err(DecoderError::msg("H.264 picture dimensions exceed 65535"));
        };
        let [Ok(luma_stride), Ok(u_stride), Ok(v_stride), ..] = frame.linesize.map(usize::try_from)
        else {
            return Err(DecoderError::msg("libavcodec picture rows run upwards"));
        };
        if u_stride != v_stride {
            return Err(DecoderError::msg(
                "libavcodec chroma planes have different strides",
            ));
        }
        let plane = |index: usize, stride: usize, rows: u16| {
            let data = frame.data[index];
            if data.is_null() {
                return Vec::new();
            }
            // SAFETY: libavcodec allocates every plane of a picture with at
            // least `rows` rows of `stride` bytes.
            unsafe { slice::from_raw_parts(data, stride * usize::from(rows)) }.to_vec()
        };
        let chroma_rows = height.div_ceil(2);
        Yuv420Frame::new(
            width,
            height,
            plane(0, luma_stride, height),
            luma_stride,
            plane(1, u_stride, chroma_rows),
            plane(2, v_stride, chroma_rows),
            u_stride,
        )
    }
}

impl H264Decoder for FfmpegH264Decoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        let planes = self.decode_planes(data)?;
        let rgba = yuv420_to_rgba(&planes, self.matrix);
        Ok(DecodedFrame::new(
            rgba,
            u32::from(planes.width()),
            u32::from(planes.height()),
        ))
    }

    fn decode_yuv420(&mut self, data: &[u8]) -> DecoderResult<Yuv420Frame> {
        self.decode_planes(data)
    }

    fn supports_yuv420(&self) -> bool {
        true
    }

    fn reset(&mut self) {
        // Flushing drops the pictures held for reference, so the next stream
        // starts from its key frame.
        // SAFETY: the context is open.
        unsafe { (self.api.flush_buffers)(self.context) };
    }
}

impl Drop for FfmpegH264Decoder {
    fn drop(&mut self) {
        // SAFETY: the frame is owned by this decoder or null, which freeing
        // accepts.
        unsafe { (self.api.frame_free)(&mut self.frame) };
        // SAFETY: the packet is owned by this decoder or null, which freeing
        // accepts.
        unsafe { (self.api.packet_free)(&mut self.packet) };
        // SAFETY: the context is owned by this decoder or null, which freeing
        // accepts.
        unsafe { (self.api.free_context)(&mut self.context) };
    }
}

/// Luma scale and offset, then V-to-R, U-to-G, V-to-G and U-to-B factors, in
/// 16.16 fixed point.
fn coefficients(matrix: YuvMatrix) -> (i32, i32, [i32; 4]) {
    match matrix {
        // 255/219, 1.596, 0.392, 0.813, 2.017
        YuvMatrix::Bt601Limited => (76_309, 16, [104_597, 25_675, 53_279, 132_201]),
        // 1, 1.5748, 0.1873, 0.4681, 1.8556
        YuvMatrix::Bt709Full => (65_536, 0, [103_206, 12_276, 30_679, 121_609]),
    }
}

fn clamp_channel(value: i32) -> u8 {
    // The clamped value is its own low byte.
    let [low, ..] = value.clamp(0, 255).to_le_bytes();
    low
}

/// Converts a planar YUV 4:2:0 picture to tightly packed RGBA with `matrix`.
fn yuv420_to_rgba(picture: &Yuv420Frame, matrix: YuvMatrix) -> Vec<u8> {
    let (width, height) = (usize::from(picture.width()), usize::from(picture.height()));
    let (scale, black, [v_to_r, u_to_g, v_to_g, u_to_b]) = coefficients(matrix);
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let (Some(luma), Some(u), Some(v)) = (
            picture.luma_row(row),
            picture.u_row(row / 2),
            picture.v_row(row / 2),
        ) else {
            break;
        };
        for (x, luma) in luma.iter().enumerate() {
            let luma = (i32::from(*luma) - black) * scale + (1 << 15);
            let u = i32::from(u[x / 2]) - 128;
            let v = i32::from(v[x / 2]) - 128;
            rgba.push(clamp_channel((luma + v_to_r * v) >> 16));
            rgba.push(clamp_channel((luma - u_to_g * u - v_to_g * v) >> 16));
            rgba.push(clamp_channel((luma + u_to_b * u) >> 16));
            rgba.push(0xFF);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The H.264 data of the MS-RDPEVOR video data example: one 480x244 key
    /// frame.
    const SAMPLE: &[u8] = include_bytes!("testdata/rdpevor-sample.h264");

    #[test]
    fn yuv420_converts_with_both_matrices() {
        // A 2x2 picture with 4-byte luma and 2-byte chroma rows:
        // limited-range white, then neutral chroma.
        let luma = vec![235, 235, 0, 0, 235, 235, 0, 0];
        let white = Yuv420Frame::new(2, 2, luma, 4, vec![128, 0], vec![128, 0], 2).unwrap();
        assert_eq!(
            yuv420_to_rgba(&white, YuvMatrix::Bt601Limited),
            [255, 255, 255, 255].repeat(4)
        );

        let black = Yuv420Frame::new(2, 2, vec![0; 4], 2, vec![128], vec![128], 1).unwrap();
        assert_eq!(
            yuv420_to_rgba(&black, YuvMatrix::Bt709Full),
            [0, 0, 0, 255].repeat(4)
        );

        // Full-range BT.709 red: Y 54, U 99, V 255.
        let red = Yuv420Frame::new(2, 2, vec![54; 4], 2, vec![99], vec![255], 1).unwrap();
        let rgba = yuv420_to_rgba(&red, YuvMatrix::Bt709Full);
        assert!(250 <= rgba[0] && rgba[1] <= 5 && rgba[2] <= 5, "{rgba:?}");
    }

    // The build environment may lack codecs-extra; run with `--ignored` where
    // libavcodec decodes H.264, as in `foundry devenv`.
    #[test]
    #[ignore = "needs a libavcodec with an H.264 decoder"]
    fn decodes_the_specification_sample() {
        // The decoder pads the 480x244 picture to whole macroblocks.
        let mut decoder = FfmpegH264Decoder::new(YuvMatrix::Bt601Limited).unwrap();
        let frame = decoder.decode(SAMPLE).unwrap();
        assert_eq!((frame.width(), frame.height()), (480, 256));
        assert_eq!(frame.data().len(), 480 * 256 * 4);
        // A second key frame decodes on the same stream, and after a reset.
        decoder.decode(SAMPLE).unwrap();
        decoder.reset();
        let planes = decoder.decode_yuv420(SAMPLE).unwrap();
        assert_eq!((planes.width(), planes.height()), (480, 256));
    }
}
