//! The parts of VA-API negi uses, declared by hand and opened at run time: no headers and no
//! link to libva, so a machine without it still runs negi. Layouts are those of VA-API 1.x,
//! checked against the C headers' sizes below.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

use super::dl::library;

pub type VADisplay = *mut c_void;
pub type VAStatus = c_int;
pub type VAId = u32;

pub type VAMessageCallback = extern "C" fn(*mut c_void, *const c_char);

library! {
    pub struct Va = "libva.so.2" {
        fn vaInitialize(VADisplay, *mut c_int, *mut c_int) -> VAStatus;
        fn vaTerminate(VADisplay) -> VAStatus;
        fn vaErrorStr(VAStatus) -> *const c_char;
        fn vaSetInfoCallback(VADisplay, Option<VAMessageCallback>, *mut c_void) -> Option<VAMessageCallback>;
        fn vaMaxNumEntrypoints(VADisplay) -> c_int;
        fn vaQueryConfigEntrypoints(VADisplay, c_int, *mut c_int, *mut c_int) -> VAStatus;
        fn vaGetConfigAttributes(VADisplay, c_int, c_int, *mut ConfigAttrib, c_int) -> VAStatus;
        fn vaCreateConfig(VADisplay, c_int, c_int, *mut ConfigAttrib, c_int, *mut VAId) -> VAStatus;
        fn vaDestroyConfig(VADisplay, VAId) -> VAStatus;
        fn vaCreateSurfaces(VADisplay, c_uint, c_uint, c_uint, *mut VAId, c_uint, *mut SurfaceAttrib, c_uint) -> VAStatus;
        fn vaDestroySurfaces(VADisplay, *mut VAId, c_int) -> VAStatus;
        fn vaCreateContext(VADisplay, VAId, c_int, c_int, c_int, *mut VAId, c_int, *mut VAId) -> VAStatus;
        fn vaDestroyContext(VADisplay, VAId) -> VAStatus;
        fn vaCreateBuffer(VADisplay, VAId, c_int, c_uint, c_uint, *mut c_void, *mut VAId) -> VAStatus;
        fn vaDestroyBuffer(VADisplay, VAId) -> VAStatus;
        fn vaMapBuffer(VADisplay, VAId, *mut *mut c_void) -> VAStatus;
        fn vaUnmapBuffer(VADisplay, VAId) -> VAStatus;
        fn vaBeginPicture(VADisplay, VAId, VAId) -> VAStatus;
        fn vaRenderPicture(VADisplay, VAId, *mut VAId, c_int) -> VAStatus;
        fn vaEndPicture(VADisplay, VAId) -> VAStatus;
        fn vaSyncSurface(VADisplay, VAId) -> VAStatus;
    }
}

library! {
    pub struct VaDrm = "libva-drm.so.2" {
        fn vaGetDisplayDRM(c_int) -> VADisplay;
    }
}

/// Both libraries, opened on first use.
pub fn libs() -> Option<(&'static Va, &'static VaDrm)> {
    static VA: OnceLock<Option<(Va, VaDrm)>> = OnceLock::new();
    VA.get_or_init(|| Some((Va::load()?, VaDrm::load()?))).as_ref().map(|(a, b)| (a, b))
}

pub fn error(va: &Va, status: VAStatus) -> String {
    let text = unsafe { (va.vaErrorStr)(status) };
    if text.is_null() {
        return format!("VA error {status}");
    }
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

pub const SUCCESS: VAStatus = 0;
pub const INVALID_ID: VAId = 0xffff_ffff;

pub const PROFILE_NONE: c_int = -1;
pub const PROFILE_H264_MAIN: c_int = 6;
pub const PROFILE_H264_CONSTRAINED_BASELINE: c_int = 13;
pub const ENTRYPOINT_ENC_SLICE: c_int = 6;
pub const ENTRYPOINT_VIDEO_PROC: c_int = 10;

pub const ATTRIB_RT_FORMAT: c_int = 0;
pub const ATTRIB_RATE_CONTROL: c_int = 5;
pub const ATTRIB_ENC_PACKED_HEADERS: c_int = 10;
pub const ATTRIB_NOT_SUPPORTED: u32 = 0x8000_0000;

pub const RT_FORMAT_YUV420: u32 = 1;
pub const RT_FORMAT_RGB32: u32 = 0x0002_0000;
pub const RC_CBR: u32 = 2;
pub const RC_VBR: u32 = 4;

pub const PACKED_SEQUENCE: u32 = 1;
pub const PACKED_SLICE: u32 = 4;
pub const PACKED_MISC: u32 = 8;
pub const PACKED_HEADER_SEQUENCE: u32 = 1;
pub const PACKED_HEADER_SLICE: u32 = 3;

pub const BUFFER_ENC_CODED: c_int = 21;
pub const BUFFER_ENC_SEQUENCE: c_int = 22;
pub const BUFFER_ENC_PICTURE: c_int = 23;
pub const BUFFER_ENC_SLICE: c_int = 24;
pub const BUFFER_PACKED_HEADER_PARAMETER: c_int = 25;
pub const BUFFER_PACKED_HEADER_DATA: c_int = 26;
pub const BUFFER_ENC_MISC: c_int = 27;
pub const BUFFER_PROC_PIPELINE: c_int = 41;

pub const MISC_FRAME_RATE: u32 = 0;
pub const MISC_RATE_CONTROL: u32 = 1;
pub const MISC_HRD: u32 = 5;

pub const PICTURE_INVALID: u32 = 1;
pub const PICTURE_SHORT_TERM_REFERENCE: u32 = 8;

pub const SURFACE_ATTRIB_PIXEL_FORMAT: c_int = 1;
pub const SURFACE_ATTRIB_MEMORY_TYPE: c_int = 6;
pub const SURFACE_ATTRIB_EXTERNAL_BUFFER_DESCRIPTOR: c_int = 7;
pub const SURFACE_ATTRIB_SETTABLE: u32 = 2;
pub const MEM_TYPE_DRM_PRIME_2: i32 = 0x4000_0000;
pub const GENERIC_INTEGER: c_int = 1;
pub const GENERIC_POINTER: c_int = 3;

pub const FOURCC_BGRX: u32 = u32::from_le_bytes(*b"BGRX");
pub const PROGRESSIVE: c_int = 1;

pub const COLOR_STANDARD_BT709: c_int = 2;
pub const COLOR_STANDARD_SRGB: c_int = 8;
pub const RANGE_REDUCED: u8 = 1;
pub const RANGE_FULL: u8 = 2;

pub const CODED_SLICE_OVERFLOW: u32 = 0x200;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ConfigAttrib {
    pub kind: c_int,
    pub value: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SurfaceAttrib {
    pub kind: c_int,
    pub flags: u32,
    pub value_type: c_int,
    /// A union of int, float and pointer.
    pub value: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PrimeObject {
    pub fd: c_int,
    pub size: u32,
    pub modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PrimeLayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PrimeDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [PrimeObject; 4],
    pub num_layers: u32,
    pub layers: [PrimeLayer; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PictureH264 {
    pub picture_id: VAId,
    pub frame_idx: u32,
    pub flags: u32,
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    pub reserved: [u32; 4],
}

impl PictureH264 {
    pub const INVALID: Self =
        Self { picture_id: INVALID_ID, frame_idx: 0, flags: PICTURE_INVALID, top_field_order_cnt: 0, bottom_field_order_cnt: 0, reserved: [0; 4] };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SequenceH264 {
    pub seq_parameter_set_id: u8,
    pub level_idc: u8,
    pub intra_period: u32,
    pub intra_idr_period: u32,
    pub ip_period: u32,
    pub bits_per_second: u32,
    pub max_num_ref_frames: u32,
    pub picture_width_in_mbs: u16,
    pub picture_height_in_mbs: u16,
    /// Bit fields, from the lowest: chroma_format_idc (2), frame_mbs_only_flag,
    /// mb_adaptive_frame_field_flag, seq_scaling_matrix_present_flag,
    /// direct_8x8_inference_flag, log2_max_frame_num_minus4 (4), pic_order_cnt_type (2),
    /// log2_max_pic_order_cnt_lsb_minus4 (4), delta_pic_order_always_zero_flag.
    pub seq_fields: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: [i32; 256],
    pub frame_cropping_flag: u8,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: u8,
    /// Bit fields, from the lowest: aspect_ratio_info_present_flag, timing_info_present_flag,
    /// bitstream_restriction_flag, log2_max_mv_length_horizontal (5),
    /// log2_max_mv_length_vertical (5), fixed_frame_rate_flag, low_delay_hrd_flag,
    /// motion_vectors_over_pic_boundaries_flag.
    pub vui_fields: u32,
    pub aspect_ratio_idc: u8,
    pub sar_width: u32,
    pub sar_height: u32,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PictureParameterH264 {
    pub curr_pic: PictureH264,
    pub reference_frames: [PictureH264; 16],
    pub coded_buf: VAId,
    pub pic_parameter_set_id: u8,
    pub seq_parameter_set_id: u8,
    pub last_picture: u8,
    pub frame_num: u16,
    pub pic_init_qp: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    /// Bit fields, from the lowest: idr_pic_flag, reference_pic_flag (2),
    /// entropy_coding_mode_flag, weighted_pred_flag, weighted_bipred_idc (2),
    /// constrained_intra_pred_flag, transform_8x8_mode_flag,
    /// deblocking_filter_control_present_flag, ...
    pub pic_fields: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SliceParameterH264 {
    pub macroblock_address: u32,
    pub num_macroblocks: u32,
    pub macroblock_info: VAId,
    pub slice_type: u8,
    pub pic_parameter_set_id: u8,
    pub idr_pic_id: u16,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_active_override_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list0: [PictureH264; 32],
    pub ref_pic_list1: [PictureH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i16; 32],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i16; 2]; 32],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i16; 2]; 32],
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RateControl {
    pub bits_per_second: u32,
    pub target_percentage: u32,
    pub window_size: u32,
    pub initial_qp: u32,
    pub min_qp: u32,
    pub basic_unit_size: u32,
    /// Bit fields, from the lowest: reset, disable_frame_skip, disable_bit_stuffing, ...
    pub rc_flags: u32,
    pub icq_quality_factor: u32,
    pub max_qp: u32,
    pub quality_factor: u32,
    pub target_frame_size: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Hrd {
    pub initial_buffer_fullness: u32,
    pub buffer_size: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameRate {
    /// Numerator in the low 16 bits, denominator (0 meaning 1) in the high.
    pub framerate: u32,
    pub framerate_flags: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PackedHeaderParameter {
    pub kind: u32,
    pub bit_length: u32,
    pub has_emulation_bytes: u8,
    pub reserved: [u32; 4],
}

#[repr(C)]
pub struct CodedSegment {
    pub size: u32,
    pub bit_offset: u32,
    pub status: u32,
    pub reserved0: u32,
    pub buf: *mut c_void,
    pub next: *mut c_void,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rectangle {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ColorProperties {
    pub chroma_sample_location: u8,
    pub color_range: u8,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProcPipeline {
    pub surface: VAId,
    pub surface_region: *const Rectangle,
    pub surface_color_standard: c_int,
    pub output_region: *const Rectangle,
    pub output_background_color: u32,
    pub output_color_standard: c_int,
    pub pipeline_flags: u32,
    pub filter_flags: u32,
    pub filters: *mut VAId,
    pub num_filters: u32,
    pub forward_references: *mut VAId,
    pub num_forward_references: u32,
    pub backward_references: *mut VAId,
    pub num_backward_references: u32,
    pub rotation_state: u32,
    pub blend_state: *const c_void,
    pub mirror_state: u32,
    pub additional_outputs: *mut VAId,
    pub num_additional_outputs: u32,
    pub input_surface_flag: u32,
    pub output_surface_flag: u32,
    pub input_color_properties: ColorProperties,
    pub output_color_properties: ColorProperties,
    pub processing_mode: c_int,
    pub output_hdr_metadata: *mut c_void,
    pub reserved: [u32; 16],
}

/// Zeroed plain data: every type here is integers, arrays and pointers, for which all zero
/// bits are a valid value (null for pointers).
pub fn zeroed<T: Copy>() -> T {
    unsafe { std::mem::zeroed() }
}

// The sizes and offsets the C headers give on 64-bit Linux (libva 2.24, VA-API 1.24).
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<PictureH264>() == 36);
    assert!(size_of::<SequenceH264>() == 1132);
    assert!(offset_of!(SequenceH264, seq_fields) == 28);
    assert!(offset_of!(SequenceH264, frame_cropping_flag) == 1068);
    assert!(offset_of!(SequenceH264, vui_parameters_present_flag) == 1088);
    assert!(offset_of!(SequenceH264, time_scale) == 1112);
    assert!(size_of::<PictureParameterH264>() == 648);
    assert!(offset_of!(PictureParameterH264, coded_buf) == 612);
    assert!(offset_of!(PictureParameterH264, frame_num) == 620);
    assert!(offset_of!(PictureParameterH264, pic_fields) == 628);
    assert!(size_of::<SliceParameterH264>() == 3140);
    assert!(offset_of!(SliceParameterH264, ref_pic_list0) == 36);
    assert!(offset_of!(SliceParameterH264, cabac_init_idc) == 3118);
    assert!(size_of::<RateControl>() == 60);
    assert!(size_of::<Hrd>() == 24);
    assert!(size_of::<FrameRate>() == 24);
    assert!(size_of::<PackedHeaderParameter>() == 28);
    assert!(size_of::<CodedSegment>() == 48);
    assert!(size_of::<SurfaceAttrib>() == 24);
    assert!(size_of::<PrimeDescriptor>() == 312);
    assert!(offset_of!(PrimeDescriptor, num_layers) == 80);
    assert!(offset_of!(PrimeDescriptor, layers) == 84);
    assert!(size_of::<ProcPipeline>() == 224);
    assert!(offset_of!(ProcPipeline, filter_flags) == 44);
    assert!(offset_of!(ProcPipeline, input_color_properties) == 132);
    assert!(offset_of!(ProcPipeline, output_color_properties) == 140);
    assert!(offset_of!(ProcPipeline, processing_mode) == 148);
    assert!(size_of::<ColorProperties>() == 8);
    assert!(size_of::<ConfigAttrib>() == 8);
};
