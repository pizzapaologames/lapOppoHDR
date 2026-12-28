//! OPPO/OnePlus (ColorOS "ProXDR") gain maps.
//!
//! Gallery HEICs, and the JPEGs the gallery converts them to, carry the HDR gain
//! map in a vendor trailer behind the actual image, where no standard decoder
//! looks for it:
//!
//! ```text
//! <image> ... <gain map JPEG> <info: 20 x f32 LE> <JSON directory> \0 "jxrs" <u32 LE>
//! ```
//!
//! The directory lists `{name, offset, length}`, with offsets counted backwards
//! from its own first byte. The final u32 is the distance from there to EOF.
//!
//! We repackage the untouched gain map with the SDR base image as an Ultra HDR
//! JPEG, which Chromium/WebView2 and WebKit render as HDR. This happens in memory
//! only; the original files are never modified.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const TRAILER_MAGIC: &[u8; 4] = b"jxrs";
const TRAILER_LEN: u64 = 8;
const MAX_DIRECTORY_LEN: u64 = 64 * 1024;
const MAX_GAIN_MAP_LEN: u64 = 64 * 1024 * 1024;
const GAIN_MAP_ENTRY: &str = "local.uhdr.gainmap.data";
const INFO_ENTRY: &str = "local.uhdr.gainmap.info";
const INFO_FLOATS: usize = 20;
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const HDRGM_NS: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";

#[derive(Debug, Clone, PartialEq)]
pub struct GainMapInfo {
    ratio_min: [f32; 3],
    ratio_max: [f32; 3],
    gamma: [f32; 3],
    offset_sdr: [f32; 3],
    offset_hdr: [f32; 3],
    capacity_min: f32,
    capacity_max: f32,
}

#[derive(Debug, Clone)]
pub struct OppoGainMap {
    pub jpeg: Vec<u8>,
    pub info: GainMapInfo,
}

#[derive(serde::Deserialize)]
struct DirectoryEntry {
    name: String,
    offset: u64,
    length: u64,
}

struct Directory {
    /// Absolute position of the directory; entry offsets count back from here.
    start: u64,
    entries: Vec<DirectoryEntry>,
}

impl Directory {
    fn read(reader: &mut (impl Read + Seek)) -> Option<Self> {
        let len = reader.seek(SeekFrom::End(0)).ok()?;
        reader.seek(SeekFrom::Start(len.checked_sub(TRAILER_LEN)?)).ok()?;
        let mut tail = [0u8; TRAILER_LEN as usize];
        reader.read_exact(&mut tail).ok()?;
        if &tail[..4] != TRAILER_MAGIC {
            return None;
        }
        let size = u64::from(u32::from_le_bytes(tail[4..].try_into().ok()?));
        if size <= TRAILER_LEN || size > MAX_DIRECTORY_LEN {
            return None;
        }
        let start = len.checked_sub(size)?;
        reader.seek(SeekFrom::Start(start)).ok()?;
        let mut json = vec![0u8; (size - TRAILER_LEN) as usize];
        reader.read_exact(&mut json).ok()?;
        while json.last() == Some(&0) {
            json.pop();
        }
        Some(Self { start, entries: serde_json::from_slice(&json).ok()? })
    }

    fn entry(&self, name: &str) -> Option<&DirectoryEntry> {
        self.entries.iter().find(|entry| {
            entry.name == name && entry.length <= entry.offset && entry.offset <= self.start
        })
    }

    fn read_entry(
        &self,
        reader: &mut (impl Read + Seek),
        name: &str,
        max_len: u64,
    ) -> Option<Vec<u8>> {
        let entry = self.entry(name).filter(|entry| entry.length <= max_len)?;
        reader.seek(SeekFrom::Start(self.start - entry.offset)).ok()?;
        let mut data = vec![0u8; entry.length as usize];
        reader.read_exact(&mut data).ok()?;
        Some(data)
    }
}

fn parse_info(bytes: &[u8]) -> Option<GainMapInfo> {
    if bytes.len() < INFO_FLOATS * 4 {
        return None;
    }
    let mut f = [0f32; INFO_FLOATS];
    for (value, chunk) in f.iter_mut().zip(bytes.chunks_exact(4)) {
        *value = f32::from_le_bytes(chunk.try_into().ok()?);
    }
    // f[0] is a version. The fields map 1:1 to the hdrgm values which the phone
    // writes itself when it exports a standard Ultra HDR JPEG.
    let rgb = |start: usize| [f[start], f[start + 1], f[start + 2]];
    let info = GainMapInfo {
        ratio_min: rgb(1),
        ratio_max: rgb(4),
        gamma: rgb(7),
        offset_sdr: rgb(10),
        offset_hdr: rgb(13),
        capacity_min: f[16],
        capacity_max: f[17],
    };
    let positive = |v: f32| v.is_finite() && v > 0.0;
    let non_negative = |v: &f32| v.is_finite() && *v >= 0.0;
    let valid = info.ratio_min.iter().chain(&info.ratio_max).chain(&info.gamma).all(|v| positive(*v))
        && info.ratio_min.iter().zip(&info.ratio_max).all(|(min, max)| min <= max)
        && info.offset_sdr.iter().chain(&info.offset_hdr).all(non_negative)
        && info.capacity_min >= 1.0
        && info.capacity_max.is_finite()
        && info.capacity_max > info.capacity_min;
    valid.then_some(info)
}

fn read_from(reader: &mut (impl Read + Seek)) -> Option<OppoGainMap> {
    let directory = Directory::read(reader)?;
    let info = parse_info(&directory.read_entry(reader, INFO_ENTRY, 4096)?)?;
    let jpeg = directory.read_entry(reader, GAIN_MAP_ENTRY, MAX_GAIN_MAP_LEN)?;
    jpeg.starts_with(&[0xFF, 0xD8, 0xFF]).then_some(OppoGainMap { jpeg, info })
}

/// Cheap probe which only reads the end of the file.
pub fn has_gain_map(file_path: &str) -> bool {
    File::open(Path::new(file_path))
        .ok()
        .and_then(|mut file| Directory::read(&mut file))
        .is_some_and(|dir| dir.entry(GAIN_MAP_ENTRY).is_some() && dir.entry(INFO_ENTRY).is_some())
}

pub fn read_gain_map(file_path: &str) -> Option<OppoGainMap> {
    read_from(&mut File::open(Path::new(file_path)).ok()?)
}

/// Turn an OPPO JPEG into an Ultra HDR JPEG without re-encoding the photo.
/// Returns the input unchanged for every other JPEG.
pub fn upgrade_jpeg(jpeg: Vec<u8>) -> Vec<u8> {
    match read_from(&mut std::io::Cursor::new(&jpeg)) {
        Some(gain_map) => match build_ultra_hdr(&jpeg, &gain_map) {
            Some(ultra_hdr) => ultra_hdr,
            None => jpeg,
        },
        None => jpeg,
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) -> Option<()> {
    let len = u16::try_from(payload.len() + 2).ok()?;
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    Some(())
}

fn xmp_packet(description: &str) -> Vec<u8> {
    let mut out = XMP_HEADER.to_vec();
    out.extend_from_slice(
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">{description}</rdf:RDF></x:xmpmeta>"
        )
        .as_bytes(),
    );
    out
}

fn gain_map_xmp(info: &GainMapInfo) -> Vec<u8> {
    let log = |v: [f32; 3]| v.map(f32::log2);
    let mut attributes = String::new();
    let mut elements = String::new();
    for (name, value) in [
        ("GainMapMin", log(info.ratio_min)),
        ("GainMapMax", log(info.ratio_max)),
        ("Gamma", info.gamma),
        ("OffsetSDR", info.offset_sdr),
        ("OffsetHDR", info.offset_hdr),
    ] {
        if value[0] == value[1] && value[1] == value[2] {
            attributes.push_str(&format!(" hdrgm:{name}=\"{:.6}\"", value[0]));
        } else {
            let items: String = value.iter().map(|v| format!("<rdf:li>{v:.6}</rdf:li>")).collect();
            elements.push_str(&format!("<hdrgm:{name}><rdf:Seq>{items}</rdf:Seq></hdrgm:{name}>"));
        }
    }
    xmp_packet(&format!(
        "<rdf:Description rdf:about=\"\" xmlns:hdrgm=\"{HDRGM_NS}\" hdrgm:Version=\"1.0\"{attributes} hdrgm:HDRCapacityMin=\"{:.6}\" hdrgm:HDRCapacityMax=\"{:.6}\" hdrgm:BaseRenditionIsHDR=\"False\">{elements}</rdf:Description>",
        info.capacity_min.log2(),
        info.capacity_max.log2(),
    ))
}

fn container_xmp(gain_map_len: usize) -> Vec<u8> {
    xmp_packet(&format!(
        "<rdf:Description rdf:about=\"\" xmlns:hdrgm=\"{HDRGM_NS}\" xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\" hdrgm:Version=\"1.0\"><Container:Directory><rdf:Seq><rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/></rdf:li><rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{gain_map_len}\"/></rdf:li></rdf:Seq></Container:Directory></rdf:Description>"
    ))
}

/// CIPA DC-007 Multi-Picture index for the primary image and its gain map.
fn mpf_payload(primary_len: u32, gain_map_len: u32, gain_map_offset: u32) -> Vec<u8> {
    let mut out = b"MPF\0MM\0*".to_vec();
    let entry = |out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]| {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&count.to_be_bytes());
        out.extend_from_slice(&value);
    };
    out.extend_from_slice(&8u32.to_be_bytes()); // first IFD
    out.extend_from_slice(&3u16.to_be_bytes());
    entry(&mut out, 0xB000, 7, 4, *b"0100");
    entry(&mut out, 0xB001, 4, 1, 2u32.to_be_bytes());
    entry(&mut out, 0xB002, 7, 32, 50u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // no further IFD
    for (attribute, len, offset) in [(0x0003_0000u32, primary_len, 0), (0, gain_map_len, gain_map_offset)] {
        out.extend_from_slice(&attribute.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&[0; 4]); // dependent images
    }
    out
}

/// Combine an SDR base JPEG and an OPPO gain map into an Ultra HDR JPEG.
pub fn build_ultra_hdr(primary: &[u8], gain_map: &OppoGainMap) -> Option<Vec<u8>> {
    if !primary.starts_with(&[0xFF, 0xD8]) || !gain_map.jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }

    let mut secondary = Vec::with_capacity(gain_map.jpeg.len() + 1024);
    secondary.extend_from_slice(&gain_map.jpeg[..2]);
    segment(&mut secondary, 0xE1, &gain_map_xmp(&gain_map.info))?;
    secondary.extend_from_slice(&gain_map.jpeg[2..]);

    // Keep leading JFIF/EXIF segments first. Drop an existing Multi-Picture index,
    // whose offsets would be stale. Never touch a file that already is Ultra HDR.
    let mut pos = 2;
    let mut leading_end = 2;
    let mut leading = true;
    let mut stale_mpf = Vec::new();
    while primary.get(pos) == Some(&0xFF) {
        let marker = *primary.get(pos + 1)?;
        if marker == 0xDA {
            break;
        }
        let len = usize::from(u16::from_be_bytes([*primary.get(pos + 2)?, *primary.get(pos + 3)?]));
        let end = pos + 2 + len;
        let payload = primary.get(pos + 4..end)?;
        if marker == 0xE1 && payload.starts_with(XMP_HEADER)
            && payload.windows(HDRGM_NS.len()).any(|w| w == HDRGM_NS.as_bytes())
        {
            return None;
        }
        leading &= marker == 0xE0 || (marker == 0xE1 && payload.starts_with(b"Exif\0"));
        if leading {
            leading_end = end;
        }
        if marker == 0xE2 && payload.starts_with(b"MPF\0") {
            stale_mpf.push(pos..end);
        }
        pos = end;
    }
    // Everything behind the primary's own EOI is the OPPO trailer.
    let image_end = primary_image_end(primary, pos)?;

    let mut out = Vec::with_capacity(image_end + secondary.len() + 2048);
    out.extend_from_slice(&primary[..leading_end]);
    segment(&mut out, 0xE1, &container_xmp(secondary.len()))?;

    let mpf_start = out.len();
    let mpf_len = 4 + mpf_payload(0, 0, 0).len();
    let removed: usize = stale_mpf.iter().map(|range| range.len()).sum();
    let primary_len = mpf_start + mpf_len + (image_end - leading_end) - removed;
    // MPF offsets are relative to the TIFF header behind marker, length and "MPF\0".
    let offset = primary_len - (mpf_start + 8);
    segment(&mut out, 0xE2, &mpf_payload(
        u32::try_from(primary_len).ok()?,
        u32::try_from(secondary.len()).ok()?,
        u32::try_from(offset).ok()?,
    ))?;
    let mut copied = leading_end;
    for range in stale_mpf {
        out.extend_from_slice(&primary[copied..range.start]);
        copied = range.end;
    }
    out.extend_from_slice(&primary[copied..image_end]);
    debug_assert_eq!(out.len(), primary_len);
    out.extend_from_slice(&secondary);
    Some(out)
}

/// Position just behind the EOI, scanning from the first SOS marker. Handles
/// progressive files, whose scans are separated by further marker segments.
fn primary_image_end(jpeg: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        if *jpeg.get(pos)? != 0xFF {
            pos += 1;
            continue;
        }
        match *jpeg.get(pos + 1)? {
            0xD9 => return Some(pos + 2),
            0x00 | 0x01 | 0xD0..=0xD7 => pos += 2, // stuffing, TEM, restart markers
            0xFF => pos += 1,                      // fill byte
            _ => pos += 2 + usize::from(u16::from_be_bytes([*jpeg.get(pos + 2)?, *jpeg.get(pos + 3)?])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xDA, 0, 2, 9, 0xFF, 0x00, 7, 0xFF, 0xD9,
    ];
    const GAIN_MAP: &[u8] = &[0xFF, 0xD8, 0xFF, 0xDB, 0, 2, 0xFF, 0xD9];

    fn info_bytes() -> Vec<u8> {
        let mut f = [0f32; INFO_FLOATS];
        f[..10].copy_from_slice(&[1.0, 1.0, 1.0, 1.0, 4.0, 4.0, 4.0, 1.0, 1.0, 1.0]);
        f[16..19].copy_from_slice(&[1.0, 4.0, 4.0]);
        f.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn with_trailer(image: &[u8]) -> Vec<u8> {
        let info = info_bytes();
        let json = format!(
            "[{{\"length\":{},\"name\":\"{GAIN_MAP_ENTRY}\",\"offset\":{},\"version\":1}},{{\"length\":80,\"name\":\"{INFO_ENTRY}\",\"offset\":80,\"version\":1}}]",
            GAIN_MAP.len(),
            GAIN_MAP.len() + info.len()
        );
        let mut out = [image, &[0; 5], GAIN_MAP, &info, json.as_bytes(), &[0], TRAILER_MAGIC].concat();
        out.extend_from_slice(&((json.len() + 1 + 8) as u32).to_le_bytes());
        out
    }

    #[test]
    fn upgrades_oppo_jpeg_and_keeps_the_photo_bytes() {
        let out = upgrade_jpeg(with_trailer(PRIMARY));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("hdrgm:GainMapMax=\"2.000000\""));
        assert!(text.contains("Item:Semantic=\"GainMap\""));
        assert!(!text.contains(GAIN_MAP_ENTRY));
        assert_eq!(&out[..8], &PRIMARY[..8]);

        // The MPF index must point at the second image.
        let mpf = out.windows(4).position(|w| w == b"MPF\0").unwrap() + 4;
        let read = |at: usize| u32::from_be_bytes(out[at..at + 4].try_into().unwrap()) as usize;
        let (primary_len, len, offset) = (read(mpf + 54), read(mpf + 70), read(mpf + 74));
        assert_eq!(primary_len, mpf + offset);
        assert_eq!(primary_len + len, out.len());
        assert_eq!(&out[primary_len..primary_len + 2], &[0xFF, 0xD8]);
        assert_eq!(&out[primary_len - 10..primary_len], &PRIMARY[8..]);

        // A second pass must not nest another gain map.
        assert_eq!(upgrade_jpeg(out.clone()), out);
    }

    #[test]
    fn leaves_other_and_damaged_files_alone() {
        assert_eq!(upgrade_jpeg(PRIMARY.to_vec()), PRIMARY);
        let good = with_trailer(PRIMARY);
        for cut in 0..good.len() {
            let _ = upgrade_jpeg(good[..cut].to_vec());
        }
        let mut bad = good.clone();
        let len = bad.len();
        bad[len - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(upgrade_jpeg(bad.clone()), bad);
        // Directory entry which points in front of the file.
        let text = String::from_utf8_lossy(&good).contains("\"offset\":88");
        assert!(text);
        let mut outside = good;
        let at = outside.windows(11).position(|w| w == b"\"offset\":88").unwrap();
        outside[at + 9..at + 11].copy_from_slice(b"99");
        let out = upgrade_jpeg(outside.clone());
        assert_eq!(out, outside);
    }

    #[test]
    fn rejects_implausible_metadata() {
        assert!(parse_info(&info_bytes()).is_some());
        assert!(parse_info(&info_bytes()[..76]).is_none());
        let mut nan = info_bytes();
        nan[16..20].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(parse_info(&nan).is_none());
    }

    /// Real camera files: LAP_OPPO_SAMPLES=<dir with .heic/.jpg> cargo test oppo_samples -- --ignored
    #[test]
    #[ignore]
    fn oppo_samples() {
        let dir = std::env::var("LAP_OPPO_SAMPLES").expect("LAP_OPPO_SAMPLES");
        let mut converted = 0;
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.to_string_lossy().into_owned();
            let started = std::time::Instant::now();
            let outputs = if crate::t_image::is_heic_path(&name) {
                vec![
                    ("4096", crate::t_heif::get_heif_display_image(&name, false).unwrap().unwrap()),
                    ("full", crate::t_heif::get_heif_display_image(&name, true).unwrap().unwrap()),
                ]
            } else if crate::t_image::is_jpeg_path(&name) {
                vec![("jpg", upgrade_jpeg(std::fs::read(&path).unwrap()))]
            } else {
                continue;
            };
            crate::t_heif::assert_tiled_decode_matches(&name);
            println!("{name}: gain map {} in {:?}", has_gain_map(&name), started.elapsed());
            if let Ok(out) = std::env::var("LAP_OPPO_OUT") {
                for (tag, data) in outputs {
                    let stem = path.file_stem().unwrap().to_string_lossy().trim_start_matches('.').to_string();
                    std::fs::write(Path::new(&out).join(format!("{stem}_{tag}.jpg")), data).unwrap();
                }
            }
            converted += 1;
        }
        assert!(converted > 0);
    }
}
