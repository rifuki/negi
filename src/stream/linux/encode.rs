//! H.264 with the GPU's own encoder through VA-API, tuned as the macOS path is: real time,
//! no B-frames, one reference picture, a keyframe only when asked. Each screen buffer is
//! scaled and turned to NV12 on the GPU (VA-API's video processing), then encoded; negi
//! writes the stream's headers itself.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr;

use super::gbm;
use super::h264::{self, Profile, Stream};
use super::va::{self, Va, VADisplay, VAId, zeroed};

/// One encoded picture: Annex B, with SPS and PPS in front when it is a keyframe.
pub struct Encoded {
    pub key: bool,
    /// Microseconds on the capture's own clock.
    pub micros: u64,
    pub data: Vec<u8>,
}

/// Where encoded pictures go. Called on the thread that encoded them.
pub type Sink = Box<dyn Fn(Encoded) + Send + Sync>;

/// How full the rate control's buffer is, in bits: a third of a second at the top rate.
fn window(bitrate: u32) -> u32 {
    bitrate / 3
}

pub struct Encoder {
    va: &'static Va,
    display: VADisplay,
    // The display uses it until it is terminated.
    _node: File,
    stream: Stream,
    bitrate: u32,
    vpp_config: VAId,
    vpp: VAId,
    config: VAId,
    context: VAId,
    /// What the encoder reads: the last screen picture, scaled and in NV12.
    picture: VAId,
    /// Reconstructed pictures, the current one and the one it refers to, in turn.
    recon: [VAId; 2],
    coded: VAId,
    /// Screen buffers imported as VA surfaces, by their place in the capture's pool.
    imported: Vec<VAId>,
    source: (u32, u32),
    /// Pictures since the last IDR; the next picture's `frame_num` and order count follow it.
    since_idr: u32,
    idr_pic_id: u32,
    turn: usize,
    has_picture: bool,
    last_micros: u64,
    sink: Sink,
}

// The display is used by one thread at a time, under the capture's lock.
unsafe impl Send for Encoder {}

fn check(va: &Va, status: va::VAStatus, what: &str) -> Result<(), String> {
    if status == va::SUCCESS { Ok(()) } else { Err(format!("{what}: {}", va::error(va, status))) }
}

extern "C" fn quiet(_: *mut c_void, _: *const std::ffi::c_char) {}

/// Whether `display` has an H.264 encoder (not the low-power one) and video processing,
/// and which profile it gives.
unsafe fn profile(va: &Va, display: VADisplay) -> Option<Profile> {
    let entrypoints = |profile: c_int| -> Vec<c_int> {
        let mut list = vec![0; unsafe { (va.vaMaxNumEntrypoints)(display) }.max(1) as usize];
        let mut count = 0;
        let status = unsafe { (va.vaQueryConfigEntrypoints)(display, profile, list.as_mut_ptr(), &mut count) };
        list.truncate(if status == va::SUCCESS { count.max(0) as usize } else { 0 });
        list
    };
    if !entrypoints(va::PROFILE_NONE).contains(&va::ENTRYPOINT_VIDEO_PROC) {
        return None;
    }
    [(va::PROFILE_H264_MAIN, Profile::Main), (va::PROFILE_H264_CONSTRAINED_BASELINE, Profile::ConstrainedBaseline)]
        .into_iter()
        .find(|(p, _)| entrypoints(*p).contains(&va::ENTRYPOINT_ENC_SLICE))
        .map(|(_, profile)| profile)
}

fn va_profile(profile: Profile) -> c_int {
    match profile {
        Profile::Main => va::PROFILE_H264_MAIN,
        Profile::ConstrainedBaseline => va::PROFILE_H264_CONSTRAINED_BASELINE,
    }
}

fn open_display(node: &Path) -> Result<(&'static Va, VADisplay, File), String> {
    let (va, drm) = va::libs().ok_or("VA-API (libva.so.2, libva-drm.so.2) is not installed")?;
    let file = std::fs::OpenOptions::new().read(true).write(true).open(node).map_err(|e| format!("{}: {e}", node.display()))?;
    let display = unsafe { (drm.vaGetDisplayDRM)(file.as_raw_fd()) };
    if display.is_null() {
        return Err("VA-API has no display on the GPU".into());
    }
    unsafe { (va.vaSetInfoCallback)(display, Some(quiet), ptr::null_mut()) };
    let (mut major, mut minor) = (0, 0);
    check(va, unsafe { (va.vaInitialize)(display, &mut major, &mut minor) }, "VA-API did not start")?;
    Ok((va, display, file))
}

/// Whether this machine can encode H.264 with VA-API on `node`, asked once.
pub fn can_encode(node: &Path) -> bool {
    let Ok((va, display, _file)) = open_display(node) else { return false };
    let found = unsafe { profile(va, display) }.is_some();
    unsafe { (va.vaTerminate)(display) };
    found
}

impl Encoder {
    /// An encoder for pictures `width` by `height`, made from screen buffers `source` in size,
    /// on the GPU at `node`.
    pub fn new(node: &Path, source: (u32, u32), width: u32, height: u32, bitrate: u32, sink: Sink) -> Result<Self, String> {
        let (va, display, file) = open_display(node)?;
        let mut encoder = Self {
            va,
            display,
            _node: file,
            stream: Stream { profile: Profile::Main, width, height },
            bitrate,
            vpp_config: va::INVALID_ID,
            vpp: va::INVALID_ID,
            config: va::INVALID_ID,
            context: va::INVALID_ID,
            picture: va::INVALID_ID,
            recon: [va::INVALID_ID; 2],
            coded: va::INVALID_ID,
            imported: Vec::new(),
            source,
            since_idr: 0,
            idr_pic_id: 0,
            turn: 0,
            has_picture: false,
            last_micros: 0,
            sink,
        };
        // On failure, Drop releases whatever was made.
        encoder.setup()?;
        Ok(encoder)
    }

    fn setup(&mut self) -> Result<(), String> {
        let (va, d) = (self.va, self.display);
        let profile = unsafe { profile(va, d) }.ok_or("the GPU has no H.264 encoder in VA-API")?;
        self.stream.profile = profile;
        let vp = va_profile(profile);

        let mut attribs = [
            va::ConfigAttrib { kind: va::ATTRIB_RT_FORMAT, value: 0 },
            va::ConfigAttrib { kind: va::ATTRIB_RATE_CONTROL, value: 0 },
            va::ConfigAttrib { kind: va::ATTRIB_ENC_PACKED_HEADERS, value: 0 },
        ];
        check(va, unsafe { (va.vaGetConfigAttributes)(d, vp, va::ENTRYPOINT_ENC_SLICE, attribs.as_mut_ptr(), 3) }, "VA-API attributes")?;
        if attribs[0].value & va::RT_FORMAT_YUV420 == 0 {
            return Err("the H.264 encoder takes no 4:2:0".into());
        }
        let control = attribs[1].value;
        // Variable rate under a ceiling: constant rate pads a still screen's empty pictures
        // up to its rate, and those are meant to be a few dozen bytes.
        let control = if control != va::ATTRIB_NOT_SUPPORTED && control & va::RC_VBR != 0 {
            va::RC_VBR
        } else {
            return Err("the H.264 encoder has no variable bitrate".into());
        };
        let packed = attribs[2].value;
        if packed == va::ATTRIB_NOT_SUPPORTED || packed & (va::PACKED_SEQUENCE | va::PACKED_SLICE) != va::PACKED_SEQUENCE | va::PACKED_SLICE {
            return Err("the H.264 encoder takes no packed headers".into());
        }
        let mut wanted = [
            va::ConfigAttrib { kind: va::ATTRIB_RT_FORMAT, value: va::RT_FORMAT_YUV420 },
            va::ConfigAttrib { kind: va::ATTRIB_RATE_CONTROL, value: control },
            va::ConfigAttrib { kind: va::ATTRIB_ENC_PACKED_HEADERS, value: packed & (va::PACKED_SEQUENCE | va::PACKED_SLICE | va::PACKED_MISC) },
        ];
        check(va, unsafe { (va.vaCreateConfig)(d, vp, va::ENTRYPOINT_ENC_SLICE, wanted.as_mut_ptr(), 3, &mut self.config) }, "the encoder's config")?;

        let (w, h) = (self.stream.mbs_wide() * 16, self.stream.mbs_high() * 16);
        let mut surfaces = [va::INVALID_ID; 3];
        check(
            va,
            unsafe { (va.vaCreateSurfaces)(d, va::RT_FORMAT_YUV420, w, h, surfaces.as_mut_ptr(), 3, ptr::null_mut(), 0) },
            "the encoder's surfaces",
        )?;
        self.picture = surfaces[0];
        self.recon = [surfaces[1], surfaces[2]];
        check(
            va,
            unsafe { (va.vaCreateContext)(d, self.config, w as c_int, h as c_int, va::PROGRESSIVE, surfaces.as_mut_ptr(), 3, &mut self.context) },
            "the encoder",
        )?;
        // A keyframe of a busy screen is the largest picture; four bytes a pixel is far more.
        check(
            va,
            unsafe { (va.vaCreateBuffer)(d, self.context, va::BUFFER_ENC_CODED, w * h * 4, 1, ptr::null_mut(), &mut self.coded) },
            "the encoder's output buffer",
        )?;

        let mut rt = [va::ConfigAttrib { kind: va::ATTRIB_RT_FORMAT, value: va::RT_FORMAT_YUV420 }];
        check(va, unsafe { (va.vaCreateConfig)(d, va::PROFILE_NONE, va::ENTRYPOINT_VIDEO_PROC, rt.as_mut_ptr(), 1, &mut self.vpp_config) }, "the scaler's config")?;
        let mut target = [self.picture];
        check(
            va,
            unsafe { (va.vaCreateContext)(d, self.vpp_config, w as c_int, h as c_int, va::PROGRESSIVE, target.as_mut_ptr(), 1, &mut self.vpp) },
            "the scaler",
        )?;
        Ok(())
    }

    pub fn profile(&self) -> Profile {
        self.stream.profile
    }

    /// Takes the screen buffer at `index` of the capture's pool as a VA surface, kept until
    /// [`Encoder::forget_buffers`].
    pub fn import(&mut self, index: usize, buffer: &gbm::Buffer) -> Result<(), String> {
        let (va, d) = (self.va, self.display);
        let mut descriptor: va::PrimeDescriptor = zeroed();
        descriptor.fourcc = va::FOURCC_BGRX;
        descriptor.width = buffer.width;
        descriptor.height = buffer.height;
        descriptor.num_objects = 1;
        descriptor.objects[0] = va::PrimeObject { fd: buffer.fd.as_raw_fd(), size: buffer.size, modifier: buffer.modifier };
        descriptor.num_layers = 1;
        descriptor.layers[0].drm_format = gbm::XRGB8888;
        descriptor.layers[0].num_planes = 1;
        descriptor.layers[0].offset[0] = buffer.offset;
        descriptor.layers[0].pitch[0] = buffer.pitch;
        let mut attribs = [
            va::SurfaceAttrib {
                kind: va::SURFACE_ATTRIB_MEMORY_TYPE,
                flags: va::SURFACE_ATTRIB_SETTABLE,
                value_type: va::GENERIC_INTEGER,
                value: va::MEM_TYPE_DRM_PRIME_2 as usize as *mut c_void,
            },
            va::SurfaceAttrib {
                kind: va::SURFACE_ATTRIB_EXTERNAL_BUFFER_DESCRIPTOR,
                flags: va::SURFACE_ATTRIB_SETTABLE,
                value_type: va::GENERIC_POINTER,
                value: (&raw mut descriptor).cast(),
            },
        ];
        let mut surface = va::INVALID_ID;
        check(
            va,
            unsafe { (va.vaCreateSurfaces)(d, va::RT_FORMAT_RGB32, buffer.width, buffer.height, &mut surface, 1, attribs.as_mut_ptr(), 2) },
            "VA-API did not take the screen buffer",
        )?;
        if self.imported.len() <= index {
            self.imported.resize(index + 1, va::INVALID_ID);
        }
        let old = std::mem::replace(&mut self.imported[index], surface);
        if old != va::INVALID_ID {
            let mut old = old;
            unsafe { (va.vaDestroySurfaces)(d, &mut old, 1) };
        }
        self.source = (buffer.width, buffer.height);
        Ok(())
    }

    pub fn forget_buffers(&mut self) {
        for mut surface in std::mem::take(&mut self.imported) {
            if surface != va::INVALID_ID {
                unsafe { (self.va.vaDestroySurfaces)(self.display, &mut surface, 1) };
            }
        }
    }

    /// Scales the screen buffer at `index` into the picture the encoder reads, BT.709 limited
    /// range, and waits until it is done, so the buffer may be captured into again.
    pub fn convert(&mut self, index: usize) -> Result<(), String> {
        let (va, d) = (self.va, self.display);
        let source = *self.imported.get(index).ok_or("no such screen buffer")?;
        let input = va::Rectangle { x: 0, y: 0, width: self.source.0 as u16, height: self.source.1 as u16 };
        let output = va::Rectangle { x: 0, y: 0, width: self.stream.width as u16, height: self.stream.height as u16 };
        let mut pipeline: va::ProcPipeline = zeroed();
        pipeline.surface = source;
        pipeline.surface_region = &input;
        pipeline.surface_color_standard = va::COLOR_STANDARD_SRGB;
        pipeline.output_region = &output;
        pipeline.output_background_color = 0xff00_0000;
        pipeline.output_color_standard = va::COLOR_STANDARD_BT709;
        pipeline.input_color_properties.color_range = va::RANGE_FULL;
        pipeline.output_color_properties = va::ColorProperties {
            color_range: va::RANGE_REDUCED,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
            ..Default::default()
        };
        let mut buffer = va::INVALID_ID;
        check(
            va,
            unsafe {
                (va.vaCreateBuffer)(
                    d,
                    self.vpp,
                    va::BUFFER_PROC_PIPELINE,
                    size_of::<va::ProcPipeline>() as u32,
                    1,
                    (&raw mut pipeline).cast(),
                    &mut buffer,
                )
            },
            "the scaler's parameters",
        )?;
        // The rectangles are read when the picture ends; they live past it.
        let run = (|| {
            check(va, unsafe { (va.vaBeginPicture)(d, self.vpp, self.picture) }, "scaling")?;
            check(va, unsafe { (va.vaRenderPicture)(d, self.vpp, &mut buffer, 1) }, "scaling")?;
            check(va, unsafe { (va.vaEndPicture)(d, self.vpp) }, "scaling")?;
            check(va, unsafe { (va.vaSyncSurface)(d, self.picture) }, "scaling")
        })();
        unsafe { (va.vaDestroyBuffer)(d, buffer) };
        run?;
        self.has_picture = true;
        Ok(())
    }

    pub fn has_picture(&self) -> bool {
        self.has_picture
    }

    /// Encodes the last converted picture, stamped `micros`, and hands it to the sink. A
    /// keyframe when `key`, and always for the first picture.
    pub fn encode(&mut self, micros: u64, key: bool) -> Result<(), String> {
        if !self.has_picture {
            return Ok(());
        }
        let idr = key || self.since_idr == 0;
        if idr {
            self.since_idr = 0;
            self.idr_pic_id = (self.idr_pic_id + 1) % 65536;
        }
        let micros = micros.max(self.last_micros + 1);
        self.last_micros = micros;
        let mut buffers = Vec::with_capacity(10);
        let made = self.parameters(idr, &mut buffers);
        let run = made.and_then(|()| self.run(&mut buffers));
        for b in buffers {
            unsafe { (self.va.vaDestroyBuffer)(self.display, b) };
        }
        let data = run?;
        self.since_idr += 1;
        self.turn ^= 1;
        (self.sink)(Encoded { key: idr, micros, data });
        Ok(())
    }

    fn buffer<T>(&self, kind: c_int, value: &mut T, out: &mut Vec<VAId>) -> Result<(), String> {
        self.bytes(kind, (value as *mut T).cast(), size_of::<T>(), out)
    }

    fn bytes(&self, kind: c_int, data: *mut c_void, size: usize, out: &mut Vec<VAId>) -> Result<(), String> {
        let mut id = va::INVALID_ID;
        check(
            self.va,
            unsafe { (self.va.vaCreateBuffer)(self.display, self.context, kind, size as u32, 1, data, &mut id) },
            "an encoder buffer",
        )?;
        out.push(id);
        Ok(())
    }

    fn misc<T: Copy>(&self, kind: u32, value: T, out: &mut Vec<VAId>) -> Result<(), String> {
        // `VAEncMiscParameterBuffer`: the type, then the parameter itself.
        let mut raw = vec![0u8; 4 + size_of::<T>()];
        raw[..4].copy_from_slice(&kind.to_ne_bytes());
        unsafe { ptr::copy_nonoverlapping((&raw const value).cast::<u8>(), raw.as_mut_ptr().add(4), size_of::<T>()) };
        self.bytes(va::BUFFER_ENC_MISC, raw.as_mut_ptr().cast(), raw.len(), out)
    }

    fn packed(&self, kind: u32, (mut data, bits): (Vec<u8>, usize), out: &mut Vec<VAId>) -> Result<(), String> {
        let mut parameter = va::PackedHeaderParameter { kind, bit_length: bits as u32, has_emulation_bytes: 1, ..Default::default() };
        self.buffer(va::BUFFER_PACKED_HEADER_PARAMETER, &mut parameter, out)?;
        self.bytes(va::BUFFER_PACKED_HEADER_DATA, data.as_mut_ptr().cast(), data.len(), out)
    }

    fn picture_h264(&self, surface: VAId, n: u32, reference: bool) -> va::PictureH264 {
        let order = (2 * n) as i32;
        va::PictureH264 {
            picture_id: surface,
            frame_idx: n % (1 << h264::FRAME_NUM_BITS),
            flags: if reference { va::PICTURE_SHORT_TERM_REFERENCE } else { 0 },
            top_field_order_cnt: order,
            bottom_field_order_cnt: order,
            reserved: [0; 4],
        }
    }

    fn parameters(&self, idr: bool, out: &mut Vec<VAId>) -> Result<(), String> {
        let s = self.stream;
        let n = self.since_idr;
        let frame_num = n % (1 << h264::FRAME_NUM_BITS);
        let current = self.recon[self.turn];
        let previous = self.recon[self.turn ^ 1];
        if idr {
            let mut seq: va::SequenceH264 = zeroed();
            seq.level_idc = s.level();
            seq.intra_period = 1 << 30;
            seq.intra_idr_period = 1 << 30;
            seq.ip_period = 1;
            seq.bits_per_second = self.bitrate;
            seq.max_num_ref_frames = 1;
            seq.picture_width_in_mbs = s.mbs_wide() as u16;
            seq.picture_height_in_mbs = s.mbs_high() as u16;
            seq.seq_fields = 1 // chroma_format_idc 4:2:0
                | 1 << 2 // frame_mbs_only_flag
                | 1 << 5 // direct_8x8_inference_flag
                | (h264::FRAME_NUM_BITS - 4) << 6
                | 2 << 10; // pic_order_cnt_type
            let (right, bottom) = s.crop();
            seq.frame_cropping_flag = u8::from(right > 0 || bottom > 0);
            seq.frame_crop_right_offset = right;
            seq.frame_crop_bottom_offset = bottom;
            seq.vui_parameters_present_flag = 1;
            seq.vui_fields = 1 << 2 // bitstream_restriction_flag
                | 15 << 3
                | 15 << 8
                | 1 << 15; // motion_vectors_over_pic_boundaries_flag
            self.buffer(va::BUFFER_ENC_SEQUENCE, &mut seq, out)?;
            let rc = va::RateControl {
                bits_per_second: self.bitrate,
                target_percentage: 100,
                window_size: (u64::from(window(self.bitrate)) * 1000 / u64::from(self.bitrate.max(1))) as u32,
                ..Default::default()
            };
            self.misc(va::MISC_RATE_CONTROL, rc, out)?;
            let hrd = va::Hrd { initial_buffer_fullness: window(self.bitrate) * 3 / 4, buffer_size: window(self.bitrate), ..Default::default() };
            self.misc(va::MISC_HRD, hrd, out)?;
            self.misc(va::MISC_FRAME_RATE, va::FrameRate { framerate: 30, ..Default::default() }, out)?;
            self.packed(va::PACKED_HEADER_SEQUENCE, s.parameter_sets(), out)?;
        }

        let mut picture: va::PictureParameterH264 = zeroed();
        picture.curr_pic = self.picture_h264(current, n, false);
        picture.reference_frames = [va::PictureH264::INVALID; 16];
        if !idr {
            picture.reference_frames[0] = self.picture_h264(previous, n - 1, true);
        }
        picture.coded_buf = self.coded;
        picture.frame_num = frame_num as u16;
        picture.pic_init_qp = 26;
        picture.pic_fields = u32::from(idr)
            | 1 << 1 // reference_pic_flag
            | u32::from(s.profile.cabac()) << 3
            | 1 << 9; // deblocking_filter_control_present_flag
        self.buffer(va::BUFFER_ENC_PICTURE, &mut picture, out)?;

        self.packed(va::PACKED_HEADER_SLICE, s.slice_header(idr, frame_num, self.idr_pic_id), out)?;
        let mut slice: va::SliceParameterH264 = zeroed();
        slice.num_macroblocks = s.mbs_wide() * s.mbs_high();
        slice.macroblock_info = va::INVALID_ID;
        slice.slice_type = if idr { h264::SLICE_I } else { h264::SLICE_P };
        slice.idr_pic_id = self.idr_pic_id as u16;
        slice.ref_pic_list0 = [va::PictureH264::INVALID; 32];
        slice.ref_pic_list1 = [va::PictureH264::INVALID; 32];
        if !idr {
            slice.ref_pic_list0[0] = self.picture_h264(previous, n - 1, true);
        }
        self.buffer(va::BUFFER_ENC_SLICE, &mut slice, out)
    }

    fn run(&self, buffers: &mut [VAId]) -> Result<Vec<u8>, String> {
        let (va, d) = (self.va, self.display);
        check(va, unsafe { (va.vaBeginPicture)(d, self.context, self.picture) }, "encoding")?;
        check(va, unsafe { (va.vaRenderPicture)(d, self.context, buffers.as_mut_ptr(), buffers.len() as c_int) }, "encoding")?;
        check(va, unsafe { (va.vaEndPicture)(d, self.context) }, "encoding")?;
        check(va, unsafe { (va.vaSyncSurface)(d, self.picture) }, "encoding")?;
        let mut mapped: *mut c_void = ptr::null_mut();
        check(va, unsafe { (va.vaMapBuffer)(d, self.coded, &mut mapped) }, "reading the picture")?;
        let mut data = Vec::new();
        let mut overflow = false;
        let mut segment = mapped as *const va::CodedSegment;
        while !segment.is_null() {
            let s = unsafe { &*segment };
            overflow |= s.status & va::CODED_SLICE_OVERFLOW != 0;
            if !s.buf.is_null() && s.size > 0 {
                data.extend_from_slice(unsafe { std::slice::from_raw_parts(s.buf as *const u8, s.size as usize) });
            }
            segment = s.next as *const va::CodedSegment;
        }
        unsafe { (va.vaUnmapBuffer)(d, self.coded) };
        if overflow {
            return Err("a picture did not fit the output buffer".into());
        }
        Ok(data)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let (va, d) = (self.va, self.display);
        self.forget_buffers();
        unsafe {
            if self.coded != va::INVALID_ID {
                (va.vaDestroyBuffer)(d, self.coded);
            }
            for context in [self.vpp, self.context] {
                if context != va::INVALID_ID {
                    (va.vaDestroyContext)(d, context);
                }
            }
            for config in [self.vpp_config, self.config] {
                if config != va::INVALID_ID {
                    (va.vaDestroyConfig)(d, config);
                }
            }
            for mut surface in [self.picture, self.recon[0], self.recon[1]] {
                if surface != va::INVALID_ID {
                    (va.vaDestroySurfaces)(d, &mut surface, 1);
                }
            }
            (va.vaTerminate)(d);
        }
    }
}
