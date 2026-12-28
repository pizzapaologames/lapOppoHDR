use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;
use std::slice;

use image::DynamicImage;

use crate::t_image::resize_dynamic_image_to_jpeg;

// Minimal libheif FFI for decoding the primary image to RGB.
// We keep this narrow to avoid pulling bindgen into the build.

#[repr(C)]
#[derive(Clone, Copy)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

#[repr(C)]
struct HeifContext(c_void);
#[repr(C)]
struct HeifImageHandle(c_void);
#[repr(C)]
struct HeifImage(c_void);

#[repr(C)]
#[derive(Default)]
struct HeifImageTiling {
    version: c_int,
    num_columns: u32,
    num_rows: u32,
    tile_width: u32,
    tile_height: u32,
    image_width: u32,
    image_height: u32,
    top_offset: u32,
    left_offset: u32,
    number_of_extra_dimensions: u8,
    extra_dimension_size: [u32; 8],
}

// libheif v1.21.x enums from heif_image.h
// heif_colorspace_RGB
const HEIF_COLORSPACE_RGB: c_int = 1;
// heif_chroma_interleaved_RGB
const HEIF_CHROMA_INTERLEAVED_RGB: c_int = 10;
// heif_chroma_interleaved_RGBA
const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
// heif_channel_interleaved
const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

unsafe extern "C" {
    fn heif_init(params: *const c_void) -> HeifError;
    fn heif_context_alloc() -> *mut HeifContext;
    fn heif_context_free(ctx: *mut HeifContext);
    fn heif_context_read_from_file(
        ctx: *mut HeifContext,
        filename: *const c_char,
        options: *const c_void,
    ) -> HeifError;
    fn heif_context_read_from_memory_without_copy(
        ctx: *mut HeifContext,
        mem: *const c_void,
        size: usize,
        options: *const c_void,
    ) -> HeifError;
    fn heif_image_handle_get_image_tiling(
        handle: *const HeifImageHandle,
        process_image_transformations: c_int,
        out_tiling: *mut HeifImageTiling,
    ) -> HeifError;
    fn heif_decoding_options_alloc() -> *mut u8;
    fn heif_decoding_options_free(options: *mut u8);
    fn heif_image_handle_decode_image_tile(
        handle: *const HeifImageHandle,
        out_img: *mut *mut HeifImage,
        colorspace: c_int,
        chroma: c_int,
        options: *const c_void,
        tile_x: u32,
        tile_y: u32,
    ) -> HeifError;
    fn heif_context_get_primary_image_handle(
        ctx: *mut HeifContext,
        handle: *mut *mut HeifImageHandle,
    ) -> HeifError;
    fn heif_image_handle_release(handle: *mut HeifImageHandle);
    fn heif_image_handle_get_width(handle: *const HeifImageHandle) -> c_int;
    fn heif_image_handle_get_height(handle: *const HeifImageHandle) -> c_int;
    fn heif_image_handle_has_alpha_channel(handle: *const HeifImageHandle) -> c_int;
    fn heif_image_handle_get_raw_color_profile_size(handle: *const HeifImageHandle) -> usize;
    fn heif_image_handle_get_raw_color_profile(
        handle: *const HeifImageHandle,
        out_data: *mut c_void,
    ) -> HeifError;

    fn heif_image_handle_get_item_id(handle: *const HeifImageHandle) -> u32;
    fn heif_item_get_transformation_properties(
        ctx: *const HeifContext,
        item: u32,
        out_list: *mut u32,
        count: c_int,
    ) -> c_int;
    fn heif_item_get_property_type(ctx: *const HeifContext, item: u32, property: u32) -> c_int;
    fn heif_item_get_property_transform_rotation_ccw(
        ctx: *const HeifContext,
        item: u32,
        property: u32,
    ) -> c_int;
    fn heif_item_get_property_transform_mirror(
        ctx: *const HeifContext,
        item: u32,
        property: u32,
    ) -> c_int;

    fn heif_decode_image(
        handle: *const HeifImageHandle,
        out_img: *mut *mut HeifImage,
        colorspace: c_int,
        chroma: c_int,
        options: *const c_void,
    ) -> HeifError;
    fn heif_image_release(img: *mut HeifImage);

    fn heif_image_get_width(img: *const HeifImage, channel: c_int) -> c_int;
    fn heif_image_get_height(img: *const HeifImage, channel: c_int) -> c_int;
    fn heif_image_get_plane_readonly(
        img: *const HeifImage,
        channel: c_int,
        out_stride: *mut c_int,
    ) -> *const u8;
}

// heif_init() loads the codec plugins of a shared libheif (e.g. the HEVC
// decoder). Call it once before the first context is allocated.
fn ensure_heif_init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        let err = heif_init(ptr::null());
        if err.code != 0 {
            eprintln!("heif_init failed: {}", fmt_heif_error(err));
        }
    });
}

fn fmt_heif_error(err: HeifError) -> String {
    if err.code == 0 {
        return "ok".to_string();
    }
    unsafe {
        let msg: String = if err.message.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(err.message)
                .to_string_lossy()
                .into_owned()
        };
        format!(
            "libheif error code={} subcode={} msg={}",
            err.code, err.subcode, msg
        )
    }
}

pub fn get_heif_dimensions(file_path: &str) -> Result<(u32, u32), String> {
    let c_path = CString::new(file_path).map_err(|_| "Invalid file path".to_string())?;
    unsafe {
        ensure_heif_init();
        let ctx = heif_context_alloc();
        if ctx.is_null() {
            return Err("Failed to allocate heif context".to_string());
        }
        struct CtxGuard(*mut HeifContext);
        impl Drop for CtxGuard {
            fn drop(&mut self) {
                unsafe { heif_context_free(self.0) }
            }
        }
        let _ctx_guard = CtxGuard(ctx);

        let err = heif_context_read_from_file(ctx, c_path.as_ptr(), ptr::null());
        if err.code != 0 {
            return Err(fmt_heif_error(err));
        }

        let mut handle: *mut HeifImageHandle = ptr::null_mut();
        let err = heif_context_get_primary_image_handle(ctx, &mut handle);
        if err.code != 0 || handle.is_null() {
            return Err(fmt_heif_error(err));
        }
        struct HandleGuard(*mut HeifImageHandle);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                unsafe { heif_image_handle_release(self.0) }
            }
        }
        let _handle_guard = HandleGuard(handle);

        let width = heif_image_handle_get_width(handle).max(0) as u32;
        let height = heif_image_handle_get_height(handle).max(0) as u32;
        if width == 0 || height == 0 {
            return Err("libheif returned empty dimensions".to_string());
        }
        Ok((width, height))
    }
}

/// Extract the embedded raw ICC color profile from a HEIF image handle, if present.
unsafe fn read_handle_icc_profile(handle: *const HeifImageHandle) -> Option<Vec<u8>> {
    let size = unsafe { heif_image_handle_get_raw_color_profile_size(handle) };
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let err = unsafe {
        heif_image_handle_get_raw_color_profile(handle, buf.as_mut_ptr() as *mut c_void)
    };
    if err.code != 0 {
        return None;
    }
    Some(buf)
}

/// Insert an ICC profile into a JPEG byte stream as standard APP2 (`ICC_PROFILE\0`) segment(s)
/// immediately after the SOI (`FF D8`) marker.
pub(crate) fn embed_icc_profile_in_jpeg(jpeg: Vec<u8>, icc: &[u8]) -> Vec<u8> {
    if icc.is_empty() || jpeg.len() < 2 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return jpeg;
    }
    // Each APP2 segment has a 2-byte length + 12-byte "ICC_PROFILE\0" + 2-byte seq/count = 16 bytes overhead.
    // Max segment payload is 65535 - 16 = 65519 bytes, max 255 chunks.
    const MAX_CHUNK: usize = 65519;
    let total_chunks = icc.len().div_ceil(MAX_CHUNK);
    if total_chunks == 0 || total_chunks > 255 {
        return jpeg;
    }

    let mut out = Vec::with_capacity(jpeg.len() + icc.len() + total_chunks * 18);
    out.extend_from_slice(&jpeg[..2]);
    for (idx, chunk) in icc.chunks(MAX_CHUNK).enumerate() {
        let seg_len = (2 + 12 + 2 + chunk.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xE2]);
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(b"ICC_PROFILE\0");
        out.push((idx + 1) as u8);
        out.push(total_chunks as u8);
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn decoder_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16)
}

/// Decode the primary image with up to `max_threads` threads.
fn decode_primary_rgb(file_path: &str, max_threads: usize) -> Result<(Vec<u8>, u32, u32, u32, Option<Vec<u8>>), String> {
    match decode_tiles_rgb(file_path, max_threads) {
        Some((rgb, width, height, icc)) => Ok((rgb, width, height, width * 3, icc)),
        None => decode_whole_primary_rgb(file_path),
    }
}

/// Position of an untransformed photo pixel in the transformed output:
/// `origin + x * step_x + y * step_y`, counted in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PixelMap {
    width: i64,
    height: i64,
    origin: i64,
    step_x: i64,
    step_y: i64,
}

fn pixel_map(width: u32, height: u32, transforms: &[Transform]) -> PixelMap {
    let (mut w, mut h) = (i64::from(width), i64::from(height));
    // x and y of the output, each as [constant, factor of x, factor of y]
    let (mut x, mut y) = ([0, 1, 0], [0, 0, 1]);
    let mirrored = |v: [i64; 3], size: i64| [size - 1 - v[0], -v[1], -v[2]];
    for transform in transforms {
        match transform {
            Transform::RotateCcw(90) => { (x, y) = (y, mirrored(x, w)); (w, h) = (h, w); }
            Transform::RotateCcw(180) => { (x, y) = (mirrored(x, w), mirrored(y, h)); }
            Transform::RotateCcw(270) => { (x, y) = (mirrored(y, h), x); (w, h) = (h, w); }
            Transform::RotateCcw(_) => {}
            Transform::FlipVertical => y = mirrored(y, h),
            Transform::FlipHorizontal => x = mirrored(x, w),
        }
    }
    let at = |i: usize| y[i] * w + x[i];
    PixelMap { width: w, height: h, origin: at(0), step_x: at(1), step_y: at(2) }
}

/// Camera HEICs are grids of independent tiles. libheif decodes those in parallel, but
/// converts the assembled image to RGB on one thread. Decoding and converting tile by tile
/// uses all cores for everything. `None`: not a plain grid, or any error; the caller then
/// decodes the image as a whole.
fn decode_tiles_rgb(file_path: &str, max_threads: usize) -> Option<(Vec<u8>, u32, u32, Option<Vec<u8>>)> {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    struct Primary(*mut HeifContext, *mut HeifImageHandle);
    impl Primary {
        /// The context borrows `file`, which has to outlive it.
        unsafe fn open(file: &[u8]) -> Option<Self> {
            unsafe {
                let ctx = heif_context_alloc();
                if ctx.is_null() {
                    return None;
                }
                let mut primary = Self(ctx, ptr::null_mut());
                let read = heif_context_read_from_memory_without_copy(ctx, file.as_ptr().cast(), file.len(), ptr::null());
                if read.code != 0
                    || heif_context_get_primary_image_handle(ctx, &mut primary.1).code != 0
                    || primary.1.is_null()
                {
                    return None;
                }
                Some(primary)
            }
        }
    }
    impl Drop for Primary {
        fn drop(&mut self) {
            unsafe {
                if !self.1.is_null() {
                    heif_image_handle_release(self.1);
                }
                heif_context_free(self.0);
            }
        }
    }
    #[derive(Clone, Copy)]
    struct Output(*mut u8);
    // Every tile is written by exactly one thread, and tiles do not overlap.
    unsafe impl Send for Output {}
    unsafe impl Sync for Output {}

    // libheif can also look up tiles of rotated images, but miscalculates the position for
    // some combinations and crashes. Decode the tiles as stored and turn them ourselves.
    struct IgnoreTransformations(*mut u8);
    unsafe impl Sync for IgnoreTransformations {} // read-only while decoding
    impl Drop for IgnoreTransformations {
        fn drop(&mut self) {
            unsafe { heif_decoding_options_free(self.0) }
        }
    }

    ensure_heif_init();
    let transforms = primary_transforms(file_path)?;
    let options = IgnoreTransformations(unsafe { heif_decoding_options_alloc() });
    if options.0.is_null() {
        return None;
    }
    // heif_decoding_options { uint8_t version; uint8_t ignore_transformations; ... }
    unsafe { *options.0.add(1) = 1 };
    let file = std::fs::read(file_path).ok()?;
    let mut tiling = HeifImageTiling::default();
    let icc = unsafe {
        let primary = Primary::open(&file)?;
        if heif_image_handle_has_alpha_channel(primary.1) != 0
            || heif_image_handle_get_image_tiling(primary.1, 0, &mut tiling).code != 0
        {
            return None;
        }
        read_handle_icc_profile(primary.1)
    };
    let HeifImageTiling { num_columns, num_rows, tile_width, tile_height, image_width, image_height, .. } = tiling;
    let tiles = num_columns.checked_mul(num_rows)?;
    if tiles < 4
        || tiling.top_offset != 0
        || tiling.left_offset != 0
        || tiling.number_of_extra_dimensions != 0
        || image_width == 0
        || image_height == 0
        || u64::from(num_columns) * u64::from(tile_width) < u64::from(image_width)
        || u64::from(num_rows) * u64::from(tile_height) < u64::from(image_height)
        || u64::from(image_width) * u64::from(image_height) > 1 << 30
    {
        return None;
    }

    let map = pixel_map(image_width, image_height, &transforms);
    let mut rgb = vec![0u8; image_width as usize * image_height as usize * 3];
    let output = Output(rgb.as_mut_ptr());
    let next = AtomicU32::new(0);
    let failed = AtomicBool::new(false);
    let options = &options;
    let decode_tile = |primary: &Primary, column: u32, row: u32| -> Option<()> {
        let output = output; // capture the Send wrapper, not the raw pointer in it
        let (left, top) = (column * tile_width, row * tile_height);
        // Tiles which lie completely outside contribute nothing.
        let width = tile_width.min(image_width.saturating_sub(left));
        let height = tile_height.min(image_height.saturating_sub(top));
        if width == 0 || height == 0 {
            return Some(());
        }
        unsafe {
            let mut img: *mut HeifImage = ptr::null_mut();
            let err = heif_image_handle_decode_image_tile(
                primary.1, &mut img, HEIF_COLORSPACE_RGB, HEIF_CHROMA_INTERLEAVED_RGB, options.0.cast(), column, row,
            );
            if err.code != 0 || img.is_null() {
                return None;
            }
            let mut stride: c_int = 0;
            let plane = heif_image_get_plane_readonly(img, HEIF_CHANNEL_INTERLEAVED, &mut stride);
            let bytes = width as usize * 3;
            let fits = !plane.is_null()
                && stride as i64 >= bytes as i64
                && heif_image_get_width(img, HEIF_CHANNEL_INTERLEAVED) >= width as c_int
                && heif_image_get_height(img, HEIF_CHANNEL_INTERLEAVED) >= height as c_int;
            if fits {
                for y in 0..height as usize {
                    let source = plane.add(y * stride as usize);
                    let start = map.origin + i64::from(left) * map.step_x + (i64::from(top) + y as i64) * map.step_y;
                    if map.step_x == 1 {
                        ptr::copy_nonoverlapping(source, output.0.add(start as usize * 3), bytes);
                    } else {
                        for x in 0..width as usize {
                            let target = (start + x as i64 * map.step_x) as usize * 3;
                            ptr::copy_nonoverlapping(source.add(x * 3), output.0.add(target), 3);
                        }
                    }
                }
            }
            heif_image_release(img);
            fits.then_some(())
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..max_threads.min(tiles as usize).max(1) {
            scope.spawn(|| {
                // libheif contexts are not shared between threads; parsing one takes ~2 ms.
                let Some(primary) = (unsafe { Primary::open(&file) }) else {
                    failed.store(true, Ordering::Relaxed);
                    return;
                };
                while !failed.load(Ordering::Relaxed) {
                    let tile = next.fetch_add(1, Ordering::Relaxed);
                    if tile >= tiles {
                        break;
                    }
                    if decode_tile(&primary, tile % num_columns, tile / num_columns).is_none() {
                        failed.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    (!failed.load(Ordering::Relaxed)).then_some((rgb, map.width as u32, map.height as u32, icc))
}

fn decode_whole_primary_rgb(file_path: &str) -> Result<(Vec<u8>, u32, u32, u32, Option<Vec<u8>>), String> {
    let c_path = CString::new(file_path).map_err(|_| "Invalid file path".to_string())?;
    unsafe {
        ensure_heif_init();
        let ctx = heif_context_alloc();
        if ctx.is_null() {
            return Err("Failed to allocate heif context".to_string());
        }
        struct CtxGuard(*mut HeifContext);
        impl Drop for CtxGuard {
            fn drop(&mut self) {
                unsafe { heif_context_free(self.0) }
            }
        }
        let _ctx_guard = CtxGuard(ctx);

        let err = heif_context_read_from_file(ctx, c_path.as_ptr(), ptr::null());
        if err.code != 0 {
            return Err(fmt_heif_error(err));
        }

        let mut handle: *mut HeifImageHandle = ptr::null_mut();
        let err = heif_context_get_primary_image_handle(ctx, &mut handle);
        if err.code != 0 || handle.is_null() {
            return Err(fmt_heif_error(err));
        }
        struct HandleGuard(*mut HeifImageHandle);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                unsafe { heif_image_handle_release(self.0) }
            }
        }
        let _handle_guard = HandleGuard(handle);

        let icc_profile = read_handle_icc_profile(handle);
        let has_alpha = heif_image_handle_has_alpha_channel(handle) != 0;

        let mut img: *mut HeifImage = ptr::null_mut();
        let chroma = if has_alpha {
            HEIF_CHROMA_INTERLEAVED_RGBA
        } else {
            HEIF_CHROMA_INTERLEAVED_RGB
        };
        let err = heif_decode_image(handle, &mut img, HEIF_COLORSPACE_RGB, chroma, ptr::null());
        if err.code != 0 || img.is_null() {
            return Err(fmt_heif_error(err));
        }
        struct ImgGuard(*mut HeifImage);
        impl Drop for ImgGuard {
            fn drop(&mut self) {
                unsafe { heif_image_release(self.0) }
            }
        }
        let _img_guard = ImgGuard(img);

        let width = heif_image_get_width(img, HEIF_CHANNEL_INTERLEAVED).max(0) as u32;
        let height = heif_image_get_height(img, HEIF_CHANNEL_INTERLEAVED).max(0) as u32;
        if width == 0 || height == 0 {
            return Err("libheif returned empty dimensions".to_string());
        }

        let mut stride: c_int = 0;
        let ptr_plane = heif_image_get_plane_readonly(img, HEIF_CHANNEL_INTERLEAVED, &mut stride);
        if ptr_plane.is_null() || stride <= 0 {
            return Err("libheif returned empty plane".to_string());
        }

        let stride_u = stride as u32;
        let decoded_row_bytes = width.saturating_mul(if has_alpha { 4 } else { 3 });
        if stride_u < decoded_row_bytes {
            return Err("libheif returned invalid stride".to_string());
        }

        let src = slice::from_raw_parts(ptr_plane, (stride_u * height) as usize);
        let mut out = vec![0u8; (width * height * 3) as usize];
        for y in 0..height {
            let src_off = (y * stride_u) as usize;
            let dst_off = (y * width * 3) as usize;
            if has_alpha {
                let src_row = &src[src_off..src_off + decoded_row_bytes as usize];
                let dst_row = &mut out[dst_off..dst_off + (width * 3) as usize];
                for (i, pixel) in src_row.chunks_exact(4).enumerate() {
                    dst_row[i * 3..i * 3 + 3].copy_from_slice(&pixel[0..3]);
                }
            } else {
                out[dst_off..dst_off + (width * 3) as usize]
                    .copy_from_slice(&src[src_off..src_off + (width * 3) as usize]);
            }
        }

        Ok((out, width, height, width * 3, icc_profile))
    }
}

pub fn get_heif_thumbnail(
    file_path: &str,
    _orientation: i32,
    thumbnail_size: u32,
) -> Result<Option<Vec<u8>>, String> {
    // Indexing runs several of these at once; leave cores for the viewer.
    match decode_primary_rgb(file_path, 4.min(decoder_threads())) {
        Ok((rgb, width, height, _row_bytes, icc_profile)) => {
            // Build a DynamicImage to reuse existing orientation + alpha handling logic.
            // libheif decode gives us RGB, no alpha here.
            let img = image::RgbImage::from_raw(width, height, rgb)
                .ok_or_else(|| "Failed to build RGB image from libheif buffer".to_string())?;
            let dyn_img = DynamicImage::ImageRgb8(img);
            // libheif already applies HEIF geometric transformations (rotation/mirroring/crop).
            let jpeg = resize_dynamic_image_to_jpeg(dyn_img, 1, thumbnail_size)?;
            Ok(Some(match icc_profile {
                Some(icc) => embed_icc_profile_in_jpeg(jpeg, &icc),
                None => jpeg,
            }))
        }
        // libde265 fails to decode some iPhone HEVC variants (e.g. multi-tile grids, HDR);
        // fall back to platform decoder (`sips` on macOS), bundled FFmpeg sidecar, or standard image decode.
        Err(_) => heif_fallback(file_path, thumbnail_size),
    }
}

pub fn get_heif_preview(
    file_path: &str,
    _orientation: i32,
    max_size: u32,
) -> Result<Option<Vec<u8>>, String> {
    match decode_primary_rgb(file_path, decoder_threads()) {
        Ok((rgb, width, height, _row_bytes, icc_profile)) => {
            let img = image::RgbImage::from_raw(width, height, rgb)
                .ok_or_else(|| "Failed to build RGB image from libheif buffer".to_string())?;
            // Preview path: keep it JPEG encoded at up to max_size (same as thumbnail sizing semantics).
            // libheif already applies HEIF geometric transformations (rotation/mirroring/crop).
            let jpeg = resize_dynamic_image_to_jpeg(DynamicImage::ImageRgb8(img), 1, max_size)?;
            Ok(Some(match icc_profile {
                Some(icc) => embed_icc_profile_in_jpeg(jpeg, &icc),
                None => jpeg,
            }))
        }
        Err(_) => heif_fallback(file_path, max_size),
    }
}

/// Longest side of the fast preview.
const DISPLAY_SIZE: u32 = 4096;
/// Full-size JPEGs kept for zooming in, around 10 MB each for 50 MP.
const FULL_SIZE_CACHE_MAX: usize = 6;

/// Full-size JPEG which is encoded in the background while the preview is on screen.
#[derive(Default)]
struct FullSizeSlot {
    result: std::sync::Mutex<Option<Result<Vec<u8>, String>>>,
    ready: std::sync::Condvar,
}
type FullSizeKey = (String, (u64, u128));
static FULL_SIZE_CACHE: std::sync::Mutex<
    std::collections::VecDeque<(FullSizeKey, std::sync::Arc<FullSizeSlot>)>,
> = std::sync::Mutex::new(std::collections::VecDeque::new());

/// Whether previews also prepare the full-size JPEG ("fast loading").
static PREPARE_FULL_SIZE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_prepare_full_size(enabled: bool) {
    PREPARE_FULL_SIZE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn full_size_slot(key: &FullSizeKey) -> Option<std::sync::Arc<FullSizeSlot>> {
    let mut cache = FULL_SIZE_CACHE.lock().ok()?;
    let index = cache.iter().position(|(cached, _)| cached == key)?;
    let entry = cache.remove(index)?;
    let slot = entry.1.clone();
    cache.push_back(entry);
    Some(slot)
}

/// JPEG for the image viewer: the photo (limited to `DISPLAY_SIZE`, or at full size for
/// zooming in) plus the OPPO gain map as Ultra HDR. The file is only decoded once: the
/// full-size JPEG is prepared from the same pixels as the preview.
pub fn get_heif_display_image(file_path: &str, full_size: bool) -> Result<Option<Vec<u8>>, String> {
    let key = crate::t_image::get_file_signature(file_path).ok().map(|signature| (file_path.to_string(), signature));
    if full_size {
        if let Some(slot) = key.as_ref().and_then(full_size_slot) {
            let mut result = slot.result.lock().map_err(|e| e.to_string())?;
            while result.is_none() {
                result = slot.ready.wait(result).map_err(|e| e.to_string())?;
            }
            if let Some(Ok(data)) = result.as_ref() {
                return Ok(Some(data.clone()));
            }
        }
    }

    let started = std::time::Instant::now();
    let (rgb, width, height, _row_bytes, icc) = match decode_primary_rgb(file_path, decoder_threads()) {
        Ok(decoded) => decoded,
        Err(error) if full_size => return Err(error),
        Err(_) => return heif_fallback(file_path, DISPLAY_SIZE),
    };
    let decoded = started.elapsed().as_millis();
    let img = image::RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| "Failed to build RGB image from libheif buffer".to_string())?;
    let gain_map = crate::t_oppo_hdr::read_gain_map(file_path)
        .and_then(|gain_map| orient_gain_map(file_path, gain_map));
    let finish = move |jpeg: Vec<u8>| {
        let base = match &icc {
            Some(icc) => embed_icc_profile_in_jpeg(jpeg, icc),
            None => jpeg,
        };
        gain_map.as_ref()
            .and_then(|gain_map| crate::t_oppo_hdr::build_ultra_hdr(&base, gain_map))
            .unwrap_or(base)
    };
    if full_size {
        return Ok(Some(finish(crate::t_jpeg::encode_rgb8(&img, 92)?)));
    }

    let preview = finish(crate::t_image::resize_rgb_image_to_jpeg(&img, DISPLAY_SIZE)?);
    crate::t_log::info("heic", &format!(
        "{width}x{height}: decoded in {decoded} ms with {} threads, preview ready after {} ms",
        decoder_threads(), started.elapsed().as_millis(),
    ));
    if let Some(key) = key.filter(|key| {
        width.max(height) > DISPLAY_SIZE
            && PREPARE_FULL_SIZE.load(std::sync::atomic::Ordering::Relaxed)
            && full_size_slot(key).is_none()
    }) {
        let slot = std::sync::Arc::new(FullSizeSlot::default());
        if let Ok(mut cache) = FULL_SIZE_CACHE.lock() {
            cache.retain(|((path, _), _)| *path != key.0);
            cache.push_back((key, slot.clone()));
            while cache.len() > FULL_SIZE_CACHE_MAX {
                cache.pop_front();
            }
        }
        std::thread::spawn(move || {
            let result = crate::t_jpeg::encode_rgb8(&img, 92).map(finish);
            if let Ok(mut target) = slot.result.lock() {
                *target = Some(result);
            }
            slot.ready.notify_all();
        });
    }
    Ok(Some(preview))
}

/// libheif bakes irot/imir into the decoded photo, but the gain map in the OPPO
/// trailer keeps the sensor orientation. Apply the same transformations to it.
/// Returns `None` (plain SDR) rather than a gain map which would not line up.
fn orient_gain_map(
    file_path: &str,
    mut gain_map: crate::t_oppo_hdr::OppoGainMap,
) -> Option<crate::t_oppo_hdr::OppoGainMap> {
    let transforms = primary_transforms(file_path)?;
    if transforms.is_empty() {
        return Some(gain_map);
    }
    let mut img = image::load_from_memory_with_format(&gain_map.jpeg, image::ImageFormat::Jpeg).ok()?;
    for transform in transforms {
        img = match transform {
            Transform::RotateCcw(90) => img.rotate270(),
            Transform::RotateCcw(180) => img.rotate180(),
            Transform::RotateCcw(270) => img.rotate90(),
            Transform::RotateCcw(_) => img,
            Transform::FlipVertical => img.flipv(),
            Transform::FlipHorizontal => img.fliph(),
        };
    }
    gain_map.jpeg = crate::t_jpeg::encode_rgb8(&img.to_rgb8(), 95).ok()?;
    Some(gain_map)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Transform {
    RotateCcw(c_int),
    FlipVertical,
    FlipHorizontal,
}

/// Geometric transformations of the primary image, in the order of application.
/// `None` if they cannot be read or include a crop, which we do not replicate.
fn primary_transforms(file_path: &str) -> Option<Vec<Transform>> {
    const IMIR: u32 = u32::from_be_bytes(*b"imir");
    const IROT: u32 = u32::from_be_bytes(*b"irot");
    let c_path = CString::new(file_path).ok()?;
    unsafe {
        ensure_heif_init();
        let ctx = heif_context_alloc();
        if ctx.is_null() {
            return None;
        }
        let mut handle: *mut HeifImageHandle = ptr::null_mut();
        let mut result = None;
        if heif_context_read_from_file(ctx, c_path.as_ptr(), ptr::null()).code == 0
            && heif_context_get_primary_image_handle(ctx, &mut handle).code == 0
            && !handle.is_null()
        {
            let item = heif_image_handle_get_item_id(handle);
            let mut ids = [0u32; 8];
            let count = heif_item_get_transformation_properties(ctx, item, ids.as_mut_ptr(), 8);
            result = ids[..count.clamp(0, 8) as usize]
                .iter()
                .map(|&id| match heif_item_get_property_type(ctx, item, id) as u32 {
                    IROT => Some(Transform::RotateCcw(
                        heif_item_get_property_transform_rotation_ccw(ctx, item, id),
                    )),
                    IMIR => match heif_item_get_property_transform_mirror(ctx, item, id) {
                        0 => Some(Transform::FlipVertical),
                        1 => Some(Transform::FlipHorizontal),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            heif_image_handle_release(handle);
        }
        heif_context_free(ctx);
        result
    }
}

fn heif_fallback(file_path: &str, max_size: u32) -> Result<Option<Vec<u8>>, String> {
    // 1. On macOS, try the system ImageIO decoder (`sips`) first.
    #[cfg(target_os = "macos")]
    {
        if let Ok(Some(data)) = crate::t_image::get_thumbnail_with_sips(file_path, max_size) {
            return Ok(Some(data));
        }
    }

    // 2. Files with a .heic/.heif/.hif extension that are actually JPEG/PNG/etc.
    // (e.g. Lightroom Sync or mismatched iOS exports). Content sniffing is cheap, so it
    // runs before spawning FFmpeg. `image` does not apply EXIF orientation, so read it here.
    if let Ok(reader) = image::ImageReader::open(file_path) {
        if let Ok(reader_with_format) = reader.with_guessed_format() {
            if reader_with_format.format().is_some() {
                if let Ok(dyn_img) = reader_with_format.decode() {
                    let orientation = crate::t_image::get_image_orientation(file_path);
                    return resize_dynamic_image_to_jpeg(dyn_img, orientation, max_size).map(Some);
                }
            }
        }
    }

    // 3. On all platforms, fall back to the bundled FFmpeg sidecar,
    // which cleanly handles multi-tile HEVC, 10-bit HDR, and iPhone HEIC variants.
    // FFmpeg autorotates by default and exports HEIF irot/imir as a display matrix.
    if let Ok(Some(data)) =
        crate::t_video::get_video_thumbnail_sync(file_path, max_size, None, None)
    {
        return Ok(Some(data));
    }

    Ok(None)
}

/// Decoding tile by tile must give exactly the pixels of libheif's own grid decoder.
#[cfg(test)]
pub(crate) fn assert_tiled_decode_matches(file_path: &str) {
    if !crate::t_image::is_heic_path(file_path) {
        return;
    }
    let started = std::time::Instant::now();
    let Some((tiled, width, height, icc)) = decode_tiles_rgb(file_path, decoder_threads()) else {
        println!("{file_path}: not a plain grid");
        return;
    };
    let tiled_time = started.elapsed();
    let (whole, w, h, _, whole_icc) = decode_whole_primary_rgb(file_path).unwrap();
    println!("{width}x{height}: tiled {tiled_time:?}, whole {:?}", started.elapsed() - tiled_time);
    assert_eq!((width, height, &icc), (w, h, &whole_icc));
    let differing = tiled.iter().zip(&whole).filter(|(a, b)| a != b).count();
    let largest = tiled.iter().zip(&whole).map(|(a, b)| a.abs_diff(*b)).max();
    assert_eq!(differing, 0, "largest difference {largest:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_map_matches_the_image_crate() {
        use Transform::*;
        let img = image::RgbImage::from_fn(5, 3, |x, y| image::Rgb([x as u8, y as u8, 0]));
        for turn in [0, 90, 180, 270] {
            for flip in [None, Some(FlipVertical), Some(FlipHorizontal)] {
                for flip_first in [false, true] {
                    let mut transforms = vec![RotateCcw(turn)];
                    if let Some(flip) = flip {
                        transforms.insert(if flip_first { 0 } else { 1 }, flip);
                    }
                    let mut expected = DynamicImage::ImageRgb8(img.clone());
                    for transform in &transforms {
                        expected = match transform {
                            RotateCcw(90) => expected.rotate270(),
                            RotateCcw(180) => expected.rotate180(),
                            RotateCcw(270) => expected.rotate90(),
                            RotateCcw(_) => expected,
                            FlipVertical => expected.flipv(),
                            FlipHorizontal => expected.fliph(),
                        };
                    }
                    let map = pixel_map(5, 3, &transforms);
                    let mut actual = image::RgbImage::new(map.width as u32, map.height as u32);
                    for (x, y, pixel) in img.enumerate_pixels() {
                        let at = (map.origin + i64::from(x) * map.step_x + i64::from(y) * map.step_y) as usize * 3;
                        let samples: &mut [u8] = &mut actual;
                        samples[at..at + 3].copy_from_slice(&pixel.0);
                    }
                    assert_eq!(actual, expected.into_rgb8(), "{transforms:?}");
                }
            }
        }
    }

    #[test]
    fn test_heif_fallback_nonexistent_file() {
        let res = heif_fallback("non_existent_file.heic", 256);
        assert!(res.is_ok());
        assert!(res.unwrap().is_none());
    }

    #[test]
    fn test_heif_fallback_mismatched_jpeg_extension() {
        let temp_dir = std::env::temp_dir();
        let test_path = temp_dir.join("lap_test_mismatched_image.heic");
        let img = image::RgbImage::new(10, 10);
        let dyn_img = DynamicImage::ImageRgb8(img);
        dyn_img
            .save_with_format(&test_path, image::ImageFormat::Jpeg)
            .unwrap();

        let res = heif_fallback(test_path.to_str().unwrap(), 256);
        let _ = std::fs::remove_file(&test_path);

        assert!(res.is_ok());
        let opt = res.unwrap();
        assert!(opt.is_some());
        assert!(!opt.unwrap().is_empty());
    }

    #[test]
    fn test_embed_icc_profile_in_jpeg() {
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xD9];
        let fake_icc = b"TEST_DISPLAY_P3_ICC";
        let out = embed_icc_profile_in_jpeg(jpeg, fake_icc);
        assert_eq!(&out[..4], &[0xFF, 0xD8, 0xFF, 0xE2]);
        assert_eq!(&out[6..18], b"ICC_PROFILE\0");
        assert_eq!(out[18], 1); // chunk 1
        assert_eq!(out[19], 1); // of 1
        assert_eq!(&out[20..20 + fake_icc.len()], fake_icc);
        assert_eq!(&out[out.len() - 2..], &[0xFF, 0xD9]);
    }
}
