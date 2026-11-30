//! The H.264 headers negi writes itself and hands to VA-API as packed headers: the sequence
//! and picture parameter sets and each slice header, as Annex B NAL units.

/// Bits written most significant first, as H.264 reads them.
#[derive(Default)]
pub struct Bits {
    bytes: Vec<u8>,
    partial: u8,
    used: u8,
}

impl Bits {
    pub fn put(&mut self, count: u32, value: u32) {
        for i in (0..count).rev() {
            self.partial = (self.partial << 1) | ((value >> i) & 1) as u8;
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.partial);
                self.partial = 0;
                self.used = 0;
            }
        }
    }

    pub fn flag(&mut self, on: bool) {
        self.put(1, u32::from(on));
    }

    /// Unsigned exp-Golomb, `ue(v)`.
    pub fn ue(&mut self, value: u32) {
        let coded = u64::from(value) + 1;
        let length = 64 - coded.leading_zeros();
        self.put(length - 1, 0);
        // At most 33 bits; the leading one goes on its own when it does not fit.
        if length > 32 {
            self.put(1, 1);
            self.put(32, coded as u32);
        } else {
            self.put(length, coded as u32);
        }
    }

    /// Signed exp-Golomb, `se(v)`.
    pub fn se(&mut self, value: i32) {
        let mapped = if value > 0 { 2 * value.unsigned_abs() - 1 } else { 2 * value.unsigned_abs() };
        self.ue(mapped);
    }

    /// `rbsp_trailing_bits()`: a one, then zeros to the byte.
    pub fn trailing(&mut self) {
        self.put(1, 1);
        while self.used != 0 {
            self.put(1, 0);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.bytes.len() * 8 + self.used as usize
    }

    /// The whole bytes, and the bits of an unfinished last byte with their count.
    fn parts(&self) -> (&[u8], u8, u8) {
        (&self.bytes, self.partial << ((8 - self.used) % 8), self.used)
    }
}

const START: [u8; 4] = [0, 0, 0, 1];

/// One NAL unit with its start code, emulation prevention applied. A header that does not
/// end on a byte (a slice header, which the encoder's slice data continues) keeps its last
/// bits unpadded: the result's bit length says where it ends.
pub fn nal(ref_idc: u8, kind: u8, payload: &Bits) -> (Vec<u8>, usize) {
    let mut out = START.to_vec();
    out.push((ref_idc << 5) | kind);
    let (whole, last, used) = payload.parts();
    escape(whole, &mut out);
    let mut bits = out.len() * 8;
    if used > 0 {
        out.push(last);
        bits += used as usize;
    }
    (out, bits)
}

/// Inserts `0x03` wherever two zero bytes would be followed by a byte of 3 or less, so no
/// start code appears inside a unit.
pub fn escape(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// CABAC, as the macOS encoder's Main.
    Main,
    /// CAVLC, for an encoder without Main.
    ConstrainedBaseline,
}

impl Profile {
    pub fn idc(self) -> u8 {
        match self {
            Profile::Main => 77,
            Profile::ConstrainedBaseline => 66,
        }
    }

    pub fn cabac(self) -> bool {
        self == Profile::Main
    }

    /// constraint_set0..5 and two reserved zero bits.
    fn constraints(self) -> u8 {
        match self {
            Profile::Main => 0b0100_0000,
            Profile::ConstrainedBaseline => 0b1100_0000,
        }
    }
}

/// What the stream is, fixed for its life.
#[derive(Clone, Copy, Debug)]
pub struct Stream {
    pub profile: Profile,
    pub width: u32,
    pub height: u32,
}

/// `frame_num` counts in this many bits; it only has to tell the one reference picture apart.
pub const FRAME_NUM_BITS: u32 = 8;

impl Stream {
    pub fn mbs_wide(&self) -> u32 {
        self.width.div_ceil(16)
    }

    pub fn mbs_high(&self) -> u32 {
        self.height.div_ceil(16)
    }

    /// The lowest level whose largest frame holds this one at 30 pictures a second.
    pub fn level(&self) -> u8 {
        let mbs = self.mbs_wide() * self.mbs_high();
        match mbs {
            0..=1620 => 30,
            1621..=3600 => 31,
            3601..=5120 => 32,
            5121..=8192 => 40,
            8193..=22080 => 50,
            _ => 51,
        }
    }

    /// Rows and columns past the picture, which the decoder crops, in pairs of pixels.
    pub fn crop(&self) -> (u32, u32) {
        ((self.mbs_wide() * 16 - self.width) / 2, (self.mbs_high() * 16 - self.height) / 2)
    }

    /// `seq_parameter_set_rbsp()`: no reordering, one reference picture, picture order from
    /// the frame number, and the colour of BT.709 limited range. The bitstream restriction
    /// tells a decoder it may show each picture as soon as it has decoded it.
    pub fn sps(&self) -> Bits {
        let mut b = Bits::default();
        b.put(8, self.profile.idc().into());
        b.put(8, self.profile.constraints().into());
        b.put(8, self.level().into());
        b.ue(0); // seq_parameter_set_id
        b.ue(FRAME_NUM_BITS - 4); // log2_max_frame_num_minus4
        b.ue(2); // pic_order_cnt_type
        b.ue(1); // max_num_ref_frames
        b.flag(false); // gaps_in_frame_num_value_allowed_flag
        b.ue(self.mbs_wide() - 1);
        b.ue(self.mbs_high() - 1);
        b.flag(true); // frame_mbs_only_flag
        b.flag(true); // direct_8x8_inference_flag
        let (right, bottom) = self.crop();
        b.flag(right > 0 || bottom > 0);
        if right > 0 || bottom > 0 {
            b.ue(0);
            b.ue(right);
            b.ue(0);
            b.ue(bottom);
        }
        b.flag(true); // vui_parameters_present_flag
        b.flag(false); // aspect_ratio_info_present_flag
        b.flag(false); // overscan_info_present_flag
        b.flag(true); // video_signal_type_present_flag
        b.put(3, 5); // video_format: unspecified
        b.flag(false); // video_full_range_flag
        b.flag(true); // colour_description_present_flag
        b.put(8, 1); // colour_primaries: BT.709
        b.put(8, 1); // transfer_characteristics: BT.709
        b.put(8, 1); // matrix_coefficients: BT.709
        b.flag(false); // chroma_loc_info_present_flag
        b.flag(false); // timing_info_present_flag
        b.flag(false); // nal_hrd_parameters_present_flag
        b.flag(false); // vcl_hrd_parameters_present_flag
        b.flag(false); // pic_struct_present_flag
        b.flag(true); // bitstream_restriction_flag
        b.flag(true); // motion_vectors_over_pic_boundaries_flag
        b.ue(0); // max_bytes_per_pic_denom
        b.ue(0); // max_bits_per_mb_denom
        b.ue(15); // log2_max_mv_length_horizontal
        b.ue(15); // log2_max_mv_length_vertical
        b.ue(0); // max_num_reorder_frames
        b.ue(1); // max_dec_frame_buffering
        b.trailing();
        b
    }

    /// `pic_parameter_set_rbsp()`.
    pub fn pps(&self) -> Bits {
        let mut b = Bits::default();
        b.ue(0); // pic_parameter_set_id
        b.ue(0); // seq_parameter_set_id
        b.flag(self.profile.cabac()); // entropy_coding_mode_flag
        b.flag(false); // bottom_field_pic_order_in_frame_present_flag
        b.ue(0); // num_slice_groups_minus1
        b.ue(0); // num_ref_idx_l0_default_active_minus1
        b.ue(0); // num_ref_idx_l1_default_active_minus1
        b.flag(false); // weighted_pred_flag
        b.put(2, 0); // weighted_bipred_idc
        b.se(0); // pic_init_qp_minus26
        b.se(0); // pic_init_qs_minus26
        b.se(0); // chroma_qp_index_offset
        b.flag(true); // deblocking_filter_control_present_flag
        b.flag(false); // constrained_intra_pred_flag
        b.flag(false); // redundant_pic_cnt_present_flag
        b.trailing();
        b
    }

    /// SPS then PPS, for the front of a keyframe.
    pub fn parameter_sets(&self) -> (Vec<u8>, usize) {
        let (mut out, _) = nal(3, 7, &self.sps());
        let (pps, _) = nal(3, 8, &self.pps());
        out.extend_from_slice(&pps);
        let bits = out.len() * 8;
        (out, bits)
    }

    /// The header of the one slice a picture is: an IDR picture, or a P picture that refers
    /// to the picture before it. Every picture is a reference for the next.
    pub fn slice_header(&self, idr: bool, frame_num: u32, idr_pic_id: u32) -> (Vec<u8>, usize) {
        let mut b = Bits::default();
        b.ue(0); // first_mb_in_slice
        b.ue(if idr { SLICE_I } else { SLICE_P }.into());
        b.ue(0); // pic_parameter_set_id
        b.put(FRAME_NUM_BITS, frame_num % (1 << FRAME_NUM_BITS));
        if idr {
            b.ue(idr_pic_id);
        }
        if !idr {
            b.flag(false); // num_ref_idx_active_override_flag
            b.flag(false); // ref_pic_list_modification_flag_l0
        }
        // dec_ref_pic_marking()
        if idr {
            b.flag(false); // no_output_of_prior_pics_flag
            b.flag(false); // long_term_reference_flag
        } else {
            b.flag(false); // adaptive_ref_pic_marking_mode_flag
        }
        if self.profile.cabac() && !idr {
            b.ue(0); // cabac_init_idc
        }
        b.se(0); // slice_qp_delta
        b.ue(0); // disable_deblocking_filter_idc
        b.se(0); // slice_alpha_c0_offset_div2
        b.se(0); // slice_beta_offset_div2
        if idr { nal(3, 5, &b) } else { nal(2, 1, &b) }
    }
}

pub const SLICE_P: u8 = 0;
pub const SLICE_I: u8 = 2;

#[cfg(test)]
mod tests {
    use super::*;

    fn bits_of(b: &Bits) -> String {
        let (whole, last, used) = b.parts();
        let mut s: String = whole.iter().map(|x| format!("{x:08b}")).collect();
        s.push_str(&format!("{last:08b}")[..used as usize]);
        s
    }

    /// Reads back what [`Bits`] wrote, to check the headers field by field.
    struct Reader<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl Reader<'_> {
        fn u(&mut self, n: u32) -> u32 {
            (0..n).fold(0, |v, _| {
                let bit = (self.bytes[self.at / 8] >> (7 - self.at % 8)) & 1;
                self.at += 1;
                (v << 1) | u32::from(bit)
            })
        }
        fn ue(&mut self) -> u32 {
            let mut zeros = 0;
            while self.u(1) == 0 {
                zeros += 1;
            }
            (1 << zeros) - 1 + self.u(zeros)
        }
        fn se(&mut self) -> i32 {
            let k = self.ue() as i32;
            if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) }
        }
    }

    #[test]
    fn exp_golomb_codes_match_the_standard_table() {
        let mut b = Bits::default();
        for v in [0, 1, 2, 3, 4, 7, 8] {
            b.ue(v);
        }
        assert_eq!(bits_of(&b), ["1", "010", "011", "00100", "00101", "0001000", "0001001"].concat());
        let mut s = Bits::default();
        for v in [0, 1, -1, 2, -2] {
            s.se(v);
        }
        assert_eq!(bits_of(&s), ["1", "010", "011", "00100", "00101"].concat());
        let mut big = Bits::default();
        big.ue(u32::MAX);
        assert_eq!(bits_of(&big), format!("{}1{}", "0".repeat(32), "0".repeat(32)));
    }

    #[test]
    fn bits_fill_bytes_from_the_top() {
        let mut b = Bits::default();
        b.put(3, 0b101);
        b.put(7, 0b1100110);
        assert_eq!(b.len(), 10);
        assert_eq!(bits_of(&b), "1011100110");
        b.trailing();
        assert_eq!(b.parts(), (&[0b1011_1001, 0b1010_0000][..], 0, 0));
    }

    #[test]
    fn start_codes_inside_a_unit_are_escaped() {
        let mut out = Vec::new();
        escape(&[0, 0, 0, 0, 0, 1, 0, 0, 4, 0, 0, 3], &mut out);
        assert_eq!(out, [0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 4, 0, 0, 3, 3]);
    }

    #[test]
    fn a_slice_header_keeps_its_unfinished_byte() {
        let stream = Stream { profile: Profile::Main, width: 1280, height: 720 };
        let (bytes, bits) = stream.slice_header(false, 1, 0);
        // Start code, NAL header, then 1 + 1 + 1 + 8 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 bits.
        assert_eq!(&bytes[..5], &[0, 0, 0, 1, 0x41]);
        assert_eq!(bits, 5 * 8 + 19);
        assert_eq!(bytes.len(), 5 + 3);
        let mut r = Reader { bytes: &bytes[5..], at: 0 };
        assert_eq!((r.ue(), r.ue(), r.ue(), r.u(8)), (0, SLICE_P.into(), 0, 1));
        let (idr, bits) = stream.slice_header(true, 0, 1);
        assert_eq!(idr[4], 0x65);
        let mut r = Reader { bytes: &idr[5..], at: 0 };
        assert_eq!((r.ue(), r.ue(), r.ue(), r.u(8), r.ue()), (0, SLICE_I.into(), 0, 0, 1));
        assert_eq!((r.u(1), r.u(1), r.se(), r.ue(), r.se(), r.se()), (0, 0, 0, 0, 0, 0));
        assert_eq!(bits, 5 * 8 + r.at);
    }

    #[test]
    fn the_sequence_parameter_set_for_720p_main() {
        let stream = Stream { profile: Profile::Main, width: 1280, height: 720 };
        let (sets, _) = stream.parameter_sets();
        // As ffmpeg's trace_headers read them in a stream from Intel's encoder: Main, level
        // 3.1, frame_num in 8 bits, order type 2, one reference, 80x45 macroblocks, BT.709
        // limited range, max_dec_frame_buffering 1.
        assert_eq!(
            sets,
            [
                0, 0, 0, 1, 0x67, 0x4d, 0x40, 0x1f, 0x95, 0xa0, 0x14, 0x01, 0x6e, 0x9a, 0x80, 0x80, 0x80, 0x83, 0xc2, 0x01, 0x0a,
                0x80, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80
            ]
        );
        let sps = stream.sps();
        let (bytes, _, _) = sps.parts();
        let mut r = Reader { bytes, at: 0 };
        assert_eq!((r.u(8), r.u(8), r.u(8)), (77, 0x40, 31));
        assert_eq!((r.ue(), r.ue(), r.ue(), r.ue(), r.u(1)), (0, FRAME_NUM_BITS - 4, 2, 1, 0));
        assert_eq!((r.ue() + 1, r.ue() + 1), (80, 45));
        assert_eq!((r.u(1), r.u(1), r.u(1)), (1, 1, 0), "frame only, 8x8 inference, no crop");
    }

    #[test]
    fn an_odd_height_is_cropped() {
        let stream = Stream { profile: Profile::ConstrainedBaseline, width: 1000, height: 562 };
        assert_eq!(stream.crop(), (4, 7));
        assert_eq!(stream.level(), 31);
        let sps = stream.sps();
        let (bytes, _, _) = sps.parts();
        let mut r = Reader { bytes, at: 0 };
        assert_eq!((r.u(8), r.u(8), r.u(8)), (66, 0xc0, 31));
        for _ in 0..4 {
            r.ue();
        }
        r.u(1);
        assert_eq!((r.ue(), r.ue(), r.u(1), r.u(1)), (62, 35, 1, 1));
        assert_eq!((r.u(1), r.ue(), r.ue(), r.ue(), r.ue()), (1, 0, 4, 0, 7));
    }
}
