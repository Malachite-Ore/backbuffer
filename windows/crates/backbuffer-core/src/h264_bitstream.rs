use crate::model::VideoCodec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedAccessUnit {
    pub length_prefixed_data: Vec<u8>,
    pub is_keyframe: bool,
    pub extracted_sequence_header: Option<Vec<u8>>,
}

pub fn parse_annex_b_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let len = data.len();
    let mut i = 0;
    let mut nalu_start: Option<usize> = None;

    while i + 2 < len {
        let is_3 = data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01;
        let is_4 = i + 3 < len
            && data[i] == 0x00
            && data[i + 1] == 0x00
            && data[i + 2] == 0x00
            && data[i + 3] == 0x01;

        if is_4 {
            if let Some(start) = nalu_start {
                if start < i {
                    nalus.push(&data[start..i]);
                }
            }
            nalu_start = Some(i + 4);
            i += 4;
        } else if is_3 {
            if let Some(start) = nalu_start {
                if start < i {
                    nalus.push(&data[start..i]);
                }
            }
            nalu_start = Some(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }

    if let Some(start) = nalu_start {
        if start < len {
            nalus.push(&data[start..len]);
        }
    }

    nalus
}

pub fn normalize_annex_b_access_unit(codec: VideoCodec, annex_b: &[u8]) -> NormalizedAccessUnit {
    let nalus = parse_annex_b_nalus(annex_b);
    let mut seq_header = Vec::new();
    let mut length_prefixed_data = Vec::new();
    let mut is_keyframe = false;

    for nalu in nalus {
        if nalu.is_empty() {
            continue;
        }
        let is_param_set = match codec {
            VideoCodec::H264 => {
                let nal_type = nalu[0] & 0x1F;
                if nal_type == 5 {
                    is_keyframe = true;
                }
                nal_type == 7 || nal_type == 8
            }
            VideoCodec::Hevc => {
                let nal_type = (nalu[0] >> 1) & 0x3F;
                if (16..=21).contains(&nal_type) {
                    is_keyframe = true;
                }
                nal_type == 32 || nal_type == 33 || nal_type == 34
            }
        };

        if is_param_set {
            seq_header.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            seq_header.extend_from_slice(nalu);
        } else {
            let nalu_len = (nalu.len() as u32).to_be_bytes();
            length_prefixed_data.extend_from_slice(&nalu_len);
            length_prefixed_data.extend_from_slice(nalu);
        }
    }

    NormalizedAccessUnit {
        length_prefixed_data,
        is_keyframe,
        extracted_sequence_header: if seq_header.is_empty() {
            None
        } else {
            Some(seq_header)
        },
    }
}
