//! Profile pictures. QED decodes every picture itself within fixed limits, crops it square,
//! re-encodes it as PNG without metadata in two sizes, and serves it from its own address. No
//! page loads an image from another host. Pictures from GitHub are fetched by a background task,
//! never inside a page request.

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_core::db::avatars;
use qed_core::read::owners;

pub use qed_core::db::avatars::{AvatarOwner, Normalised, Size, Source};

use crate::identity::GitHub;
use crate::state::{AppState, Shared};

pub mod budget;

/// The largest file QED reads: an upload, or an answer from GitHub.
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// The largest width or height QED decodes.
pub const MAX_SIDE: u32 = 6000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AvatarError {
    #[error("The image is larger than 2 MB.")]
    TooLarge,
    #[error("Upload a PNG or JPEG image.")]
    Format,
    #[error("The image is larger than 6000 by 6000 pixels.")]
    Dimensions,
    #[error("The image could not be read.")]
    Decode,
}

/// Decode `bytes` as a PNG or JPEG file, crop the centre square, and re-encode it as PNG at 460
/// and 96 pixels. The file's size and its declared width and height are checked before anything
/// is decoded, so a hostile file cannot make QED allocate more than a 6000 by 6000 picture needs.
/// A JPEG file's orientation is applied; every other piece of metadata is dropped.
pub fn normalise(bytes: &[u8]) -> Result<Normalised, AvatarError> {
    if bytes.len() > MAX_BYTES {
        return Err(AvatarError::TooLarge);
    }
    let square = if bytes.starts_with(PNG_MAGIC) {
        let (w, h) = png_size(bytes)?;
        check_size(w, h)?;
        decode_png(bytes)?
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let header = jpeg_header(bytes)?;
        check_size(header.width, header.height)?;
        let square = decode_jpeg(bytes)?;
        orient(square, header.orientation)
    } else {
        return Err(AvatarError::Format);
    };
    let large = resize(square, LARGE)?;
    let small = resize(
        Square {
            side: large.side,
            rgba: large.rgba.clone(),
        },
        SMALL,
    )?;
    let large = encode(large, LARGE_LIMIT)?;
    let small = encode(small, SMALL_LIMIT)?;
    use sha2::Digest;
    let sha256 = hex::encode(sha2::Sha256::digest(&large));
    Ok(Normalised {
        large,
        small,
        sha256,
    })
}

/// The two sizes, in pixels.
const LARGE: u32 = 460;
const SMALL: u32 = 96;
/// The most bytes the database takes for each size (`avatars.large` and `avatars.small`).
const LARGE_LIMIT: usize = 524_288;
const SMALL_LIMIT: usize = 131_072;

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn check_size(w: u32, h: u32) -> Result<(), AvatarError> {
    if w == 0 || h == 0 {
        Err(AvatarError::Decode)
    } else if w > MAX_SIDE || h > MAX_SIDE {
        Err(AvatarError::Dimensions)
    } else {
        Ok(())
    }
}

/// Width and height from the IHDR chunk, which a PNG file must start with.
fn png_size(bytes: &[u8]) -> Result<(u32, u32), AvatarError> {
    let header = bytes.get(8..24).ok_or(AvatarError::Decode)?;
    if &header[4..8] != b"IHDR" {
        return Err(AvatarError::Decode);
    }
    let be = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    Ok((be(&header[8..12]), be(&header[12..16])))
}

/// A square picture as straight RGBA, eight bits a channel.
struct Square {
    side: u32,
    rgba: Vec<u8>,
}

/// The centre square of a decoded picture of `channels` samples a pixel, as RGBA.
fn crop(pixels: &[u8], w: u32, h: u32, channels: usize) -> Result<Square, AvatarError> {
    let side = w.min(h);
    let (x0, y0) = ((w - side) / 2, (h - side) / 2);
    let (w, side_us) = (w as usize, side as usize);
    if pixels.len() < w * h as usize * channels {
        return Err(AvatarError::Decode);
    }
    let mut rgba = Vec::with_capacity(side_us * side_us * 4);
    for y in 0..side_us {
        let row = (y0 as usize + y) * w + x0 as usize;
        let row = &pixels[row * channels..(row + side_us) * channels];
        for p in row.chunks_exact(channels) {
            rgba.extend_from_slice(&match *p {
                [g] => [g, g, g, 255],
                [g, a] => [g, g, g, a],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a] => [r, g, b, a],
                _ => return Err(AvatarError::Decode),
            });
        }
    }
    Ok(Square { side, rgba })
}

fn decode_png(bytes: &[u8]) -> Result<Square, AvatarError> {
    let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(png::Transformations::normalize_to_color8());
    d.set_ignore_text_chunk(true);
    d.set_ignore_iccp_chunk(true);
    let mut r = d.read_info().map_err(|_| AvatarError::Decode)?;
    let (w, h) = (r.info().width, r.info().height);
    check_size(w, h)?;
    let size = r.output_buffer_size().ok_or(AvatarError::Decode)?;
    let mut buf = vec![0; size];
    let info = r.next_frame(&mut buf).map_err(|_| AvatarError::Decode)?;
    crop(&buf, info.width, info.height, info.color_type.samples())
}

/// What QED reads from a JPEG file before decoding it.
#[derive(Debug, PartialEq, Eq)]
struct JpegHeader {
    width: u32,
    height: u32,
    /// The EXIF orientation, 1 to 8; 1 when the file does not say.
    orientation: u8,
}

/// Walk the markers up to the first scan: the frame's size and the EXIF orientation.
fn jpeg_header(bytes: &[u8]) -> Result<JpegHeader, AvatarError> {
    let mut orientation = 1;
    let mut i = 2;
    loop {
        // Markers may be padded with any number of 0xFF bytes.
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        let (Some(&0xFF), Some(&marker)) = (bytes.get(i), bytes.get(i + 1)) else {
            return Err(AvatarError::Decode);
        };
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return Err(AvatarError::Decode);
        }
        let len = bytes
            .get(i + 2..i + 4)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
            .filter(|l| *l >= 2)
            .ok_or(AvatarError::Decode)?;
        let data = bytes.get(i + 4..i + 2 + len).ok_or(AvatarError::Decode)?;
        match marker {
            0xE1 if data.starts_with(b"Exif\0\0") => {
                orientation = exif_orientation(&data[6..]).unwrap_or(1);
            }
            // Start of frame, every kind but the huffman, arithmetic coding and DNL tables.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let d = data.get(1..5).ok_or(AvatarError::Decode)?;
                return Ok(JpegHeader {
                    height: u32::from(u16::from_be_bytes([d[0], d[1]])),
                    width: u32::from(u16::from_be_bytes([d[2], d[3]])),
                    orientation,
                });
            }
            _ => {}
        }
        i += 2 + len;
    }
}

/// The orientation tag (0x0112) of the first image file directory of a TIFF structure.
fn exif_orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b = tiff.get(at..at + 2)?;
        Some(if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |at: usize| {
        let b = tiff.get(at..at + 4)?;
        Some(if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    let ifd = usize::try_from(u32_at(4)?).ok()?;
    let entries = usize::from(u16_at(ifd)?);
    (0..entries).find_map(|n| {
        let at = ifd + 2 + n * 12;
        (u16_at(at)? == 0x0112 && u16_at(at + 2)? == 3)
            .then(|| u16_at(at + 8))
            .flatten()
            .and_then(|v| u8::try_from(v).ok())
            .filter(|v| (1..=8).contains(v))
    })
}

fn decode_jpeg(bytes: &[u8]) -> Result<Square, AvatarError> {
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    let options = DecoderOptions::default()
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_strict_mode(true);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    d.decode_headers().map_err(|_| AvatarError::Decode)?;
    let (w, h) = d.dimensions().ok_or(AvatarError::Decode)?;
    let (w, h) = (
        u32::try_from(w).map_err(|_| AvatarError::Decode)?,
        u32::try_from(h).map_err(|_| AvatarError::Decode)?,
    );
    check_size(w, h)?;
    let pixels = d.decode().map_err(|_| AvatarError::Decode)?;
    crop(&pixels, w, h, 3)
}

/// Turn a square as EXIF orientation `o` says, so that it shows upright.
fn orient(sq: Square, o: u8) -> Square {
    if o <= 1 || o > 8 {
        return sq;
    }
    let s = sq.side as usize;
    let mut out = vec![0; sq.rgba.len()];
    for y in 0..s {
        for x in 0..s {
            let (sx, sy) = match o {
                2 => (s - 1 - x, y),
                3 => (s - 1 - x, s - 1 - y),
                4 => (x, s - 1 - y),
                5 => (y, x),
                6 => (y, s - 1 - x),
                7 => (s - 1 - y, s - 1 - x),
                _ => (s - 1 - y, x),
            };
            let (from, to) = ((sy * s + sx) * 4, (y * s + x) * 4);
            out[to..to + 4].copy_from_slice(&sq.rgba[from..from + 4]);
        }
    }
    Square {
        side: sq.side,
        rgba: out,
    }
}

/// Scale a square to `target` pixels: halve it while it is at least twice as large, each step an
/// exact average of four pixels, then one bicubic step. Edges are clamped, so a picture keeps its
/// colour up to the border.
fn resize(sq: Square, target: u32) -> Result<Square, AvatarError> {
    let mut rgba = sq.rgba;
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    let size = tiny_skia::IntSize::from_wh(sq.side, sq.side).ok_or(AvatarError::Decode)?;
    let mut current = tiny_skia::Pixmap::from_vec(rgba, size).ok_or(AvatarError::Decode)?;
    while current.width() / 2 >= target {
        current = scale(
            &current,
            current.width() / 2,
            tiny_skia::FilterQuality::Bilinear,
        )?;
    }
    if current.width() != target {
        current = scale(&current, target, tiny_skia::FilterQuality::Bicubic)?;
    }
    Ok(Square {
        side: target,
        rgba: current.take_demultiplied(),
    })
}

fn scale(
    from: &tiny_skia::Pixmap,
    side: u32,
    quality: tiny_skia::FilterQuality,
) -> Result<tiny_skia::Pixmap, AvatarError> {
    let mut to = tiny_skia::Pixmap::new(side, side).ok_or(AvatarError::Decode)?;
    let k = side as f32 / from.width() as f32;
    let paint = tiny_skia::Paint {
        shader: tiny_skia::Pattern::new(
            from.as_ref(),
            tiny_skia::SpreadMode::Pad,
            quality,
            1.0,
            tiny_skia::Transform::from_scale(k, k),
        ),
        blend_mode: tiny_skia::BlendMode::Source,
        anti_alias: false,
        ..tiny_skia::Paint::default()
    };
    let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, side as f32, side as f32)
        .ok_or(AvatarError::Decode)?;
    to.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
    Ok(to)
}

/// Encode as PNG with only the critical chunks: RGB when every pixel is opaque, else RGBA. A
/// photograph full of noise may not fit the column at full precision; then the lowest bits of
/// each channel are dropped, a step at a time, until it does.
fn encode(sq: Square, limit: usize) -> Result<Vec<u8>, AvatarError> {
    let opaque = sq.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let samples: Vec<u8> = if opaque {
        sq.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect()
    } else {
        sq.rgba
    };
    for dropped in [0u8, 2, 3, 4, 6] {
        let mask = 0xFFu8 << dropped;
        let data: Vec<u8> = samples.iter().map(|b| b & mask).collect();
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, sq.side, sq.side);
            e.set_color(if opaque {
                png::ColorType::Rgb
            } else {
                png::ColorType::Rgba
            });
            e.set_depth(png::BitDepth::Eight);
            e.set_compression(png::Compression::High);
            e.set_filter(png::Filter::Adaptive);
            let mut w = e.write_header().map_err(|_| AvatarError::Decode)?;
            w.write_image_data(&data).map_err(|_| AvatarError::Decode)?;
            w.finish().map_err(|_| AvatarError::Decode)?;
        }
        if out.len() <= limit {
            return Ok(out);
        }
    }
    Err(AvatarError::Decode)
}

/// Why a picture was not decoded.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("Too many pictures are being processed. Try again in a minute.")]
    Busy,
    #[error(transparent)]
    Picture(#[from] AvatarError),
    #[error("QED could not process this picture. Try again in a minute.")]
    Failed,
}

/// [`normalise`] on a blocking thread, with at most [`crate::state::AVATAR_DECODES`] pictures
/// decoded at once. A caller that gets no turn within `wait` is told `Busy`, so no upload or
/// fetch holds its bytes in a queue without end.
pub async fn decode(
    st: &AppState,
    bytes: Vec<u8>,
    wait: std::time::Duration,
) -> Result<Normalised, DecodeError> {
    let turn = st.avatar_decodes.clone().acquire_owned();
    let permit = tokio::time::timeout(wait, turn)
        .await
        .map_err(|_| DecodeError::Busy)?
        .map_err(|_| DecodeError::Failed)?;
    tokio::task::spawn_blocking(move || {
        let done = normalise(&bytes);
        drop(permit);
        done
    })
    .await
    .map_err(|_| DecodeError::Failed)?
    .map_err(DecodeError::Picture)
}

/// How long a picture from GitHub is kept before QED asks GitHub again.
const WEEK: chrono::TimeDelta = chrono::TimeDelta::days(7);

/// The site address of `owner`'s picture at 460 pixels, `{page}/avatar/{sha256}.png`, if it has
/// one. [`small`] gives the 96 pixel one. Until a picture is stored, pages draw initials.
pub async fn url(st: &AppState, owner: &AvatarOwner) -> Option<String> {
    match avatars::address(&st.db, owner).await {
        Ok(found) => found.map(|(name, sha)| format!("{}/avatar/{sha}.png", owners::page(&name))),
        Err(e) => {
            tracing::warn!(error = %e, "reading a picture's address failed");
            None
        }
    }
}

/// The 96 pixel picture's address, from the address [`url`] gave.
pub fn small(url: &str) -> String {
    match url.strip_suffix(".png") {
        Some(stem) => format!("{stem}-96.png"),
        None => url.to_string(),
    }
}

/// How long a background fetch waits for its turn to decode before it gives up.
const DECODE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Fetch `owner`'s picture from GitHub in a background task, if none is stored or the stored one
/// came from GitHub more than a week ago. An uploaded picture is never replaced. `github_id` is
/// GitHub's numeric ID of the account; without one, an unclaimed owner's login is looked up first.
/// The caller never waits: this only checks whether a fetch is due and starts it. Fetches stay
/// within the process's [`budget`]: one over it is skipped, and a later page read tries again.
pub fn refresh_github(st: Shared, owner: AvatarOwner, github_id: Option<String>) {
    let Some(gh) = st.github.clone() else {
        return;
    };
    if !st.avatar_fetch_due(&owner) {
        return;
    }
    let Some(turn) = st.avatar_budget.start() else {
        st.avatar_fetch_skipped(&owner);
        return;
    };
    tokio::spawn(async move {
        let done = fetch(&st, gh.as_ref(), &owner, github_id).await;
        drop(turn);
        match done {
            Ok(Fetch::Done) => st.avatar_fetched(&owner, true),
            Ok(Fetch::OverBudget) => st.avatar_fetch_skipped(&owner),
            Err(e) => {
                tracing::warn!(error = %e, ?owner, "fetching a picture from GitHub failed");
                st.avatar_fetched(&owner, false);
            }
        }
    });
}

/// How a fetch ended without an error.
enum Fetch {
    /// The picture is stored, or there is none to store.
    Done,
    /// The hour's budget of calls to GitHub was spent before this fetch asked.
    OverBudget,
}

async fn fetch(
    st: &AppState,
    gh: &dyn GitHub,
    owner: &AvatarOwner,
    github_id: Option<String>,
) -> Result<Fetch, Box<dyn std::error::Error + Send + Sync>> {
    if let AvatarOwner::Identity(id) = owner
        && avatars::removed(&st.db, *id).await?
    {
        // The account removed its picture: GitHub's does not come back.
        return Ok(Fetch::Done);
    }
    // A picture fetched recently, by this replica or another, needs no call to GitHub.
    match avatars::stored_at(&st.db, owner).await? {
        Some((_, Source::Upload)) => return Ok(Fetch::Done),
        Some((at, Source::GitHub)) if chrono::Utc::now() - at < WEEK => return Ok(Fetch::Done),
        _ => {}
    }
    if !st.avatar_budget.take() {
        return Ok(Fetch::OverBudget);
    }
    let id = match (github_id, owner) {
        (Some(id), _) => id,
        (None, AvatarOwner::GitHub(login)) => match gh.account_id(login).await? {
            Some(id) => id.to_string(),
            // No GitHub account has the login now: the page keeps its initials.
            None => return Ok(Fetch::Done),
        },
        (None, AvatarOwner::Identity(_)) => return Ok(Fetch::Done),
    };
    let bytes = gh.avatar(&id).await?;
    let pic = decode(st, bytes, DECODE_WAIT).await?;
    avatars::put(&st.db, owner, Source::GitHub, &pic).await?;
    Ok(Fetch::Done)
}

/// `GET /{page}/avatar/{sha256}.png` and `…/{sha256}-96.png`. The address names the content, so
/// it is cached for a year; once the owner changes the picture, the old address is not found.
pub async fn serve(
    State(st): State<Shared>,
    Path((page, file)): Path<(String, String)>,
) -> Response {
    let not_found = || (StatusCode::NOT_FOUND, "There is no such picture.").into_response();
    let Some(name) = page_name(&page) else {
        return not_found();
    };
    let (sha, size) = match file.strip_suffix("-96.png") {
        Some(sha) => (sha, Size::Small),
        None => match file.strip_suffix(".png") {
            Some(sha) => (sha, Size::Large),
            None => return not_found(),
        },
    };
    if sha.len() != 64 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return not_found();
    }
    match avatars::by_name(&st.db, name, sha, size).await {
        Ok(Some(bytes)) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            bytes,
        )
            .into_response(),
        Ok(None) => not_found(),
        Err(e) => {
            tracing::warn!(error = %e, "reading a picture failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "QED could not read this picture. Try again in a moment.",
            )
                .into_response()
        }
    }
}

/// The name in a page segment, only in the one form [`owners::page`] writes: lower case, and
/// with `@` exactly when the name is reserved for a page of QED.
fn page_name(page: &str) -> Option<&str> {
    let (name, at) = match page.strip_prefix('@') {
        Some(name) => (name, true),
        None => (page, false),
    };
    (owners::valid_login(name)
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && qed_core::names::is_reserved(name) == at)
        .then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/avatars/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// Width, height and the names of every chunk of a PNG file.
    fn png_chunks(bytes: &[u8]) -> (u32, u32, Vec<String>) {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let mut names = Vec::new();
        let mut i = 8;
        while i + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
            names.push(String::from_utf8_lossy(&bytes[i + 4..i + 8]).to_string());
            i += 12 + len;
        }
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        (w, h, names)
    }

    /// The colour at (x, y) of a PNG, as RGBA.
    fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
        let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
        d.set_transformations(png::Transformations::ALPHA);
        let mut r = d.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        let channels = info.color_type.samples();
        let at = ((y * info.width + x) as usize) * channels;
        let p = &buf[at..at + channels];
        match channels {
            4 => [p[0], p[1], p[2], p[3]],
            2 => [p[0], p[0], p[0], p[1]],
            n => panic!("{n} channels"),
        }
    }

    #[test]
    fn one_pixel_becomes_both_sizes() {
        let n = normalise(&fixture("one-pixel.png")).unwrap();
        let (w, h, chunks) = png_chunks(&n.large);
        assert_eq!((w, h), (460, 460));
        assert_eq!(chunks, ["IHDR", "IDAT", "IEND"]);
        let (w, h, _) = png_chunks(&n.small);
        assert_eq!((w, h), (96, 96));
        // One colour all the way to the edges: nothing fades out.
        for (x, y) in [(0, 0), (459, 459), (230, 230), (0, 459)] {
            assert_eq!(pixel(&n.large, x, y), [0x3a, 0x6e, 0xa5, 255], "({x}, {y})");
        }
        use sha2::Digest;
        assert_eq!(n.sha256, hex::encode(sha2::Sha256::digest(&n.large)));
    }

    #[test]
    fn jpeg_metadata_is_dropped_and_its_orientation_applied() {
        let src = fixture("exif-rotated.jpg");
        assert!(src.windows(4).any(|w| w == b"Exif"));
        let n = normalise(&src).unwrap();
        for png in [&n.large, &n.small] {
            let (_, _, chunks) = png_chunks(png);
            assert_eq!(chunks, ["IHDR", "IDAT", "IEND"]);
            assert!(!png.windows(4).any(|w| w == b"eXIf" || w == b"tEXt"));
            assert!(!png.windows(15).any(|w| w == b"QED test camera"));
        }
        // The file is red on the left and blue on the right, and says to turn it a quarter
        // clockwise: red ends on top.
        let top = pixel(&n.large, 230, 40);
        let bottom = pixel(&n.large, 230, 420);
        assert!(top[0] > 200 && top[2] < 60, "top {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "bottom {bottom:?}");
    }

    /// A 3 by 2 PNG of `color` and `depth`, every sample `value`.
    fn png_of(color: png::ColorType, depth: png::BitDepth, value: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, 3, 2);
        e.set_color(color);
        e.set_depth(depth);
        if color == png::ColorType::Indexed {
            e.set_palette(vec![value, value, value]);
        }
        let bits = depth as usize * color.samples();
        let row = (3 * bits).div_ceil(8);
        let fill = if color == png::ColorType::Indexed {
            0
        } else {
            value
        };
        let mut w = e.write_header().unwrap();
        w.write_image_data(&vec![fill; row * 2]).unwrap();
        w.finish().unwrap();
        out
    }

    #[test]
    fn every_png_colour_type_decodes() {
        use png::{BitDepth, ColorType};
        for (color, depth) in [
            (ColorType::Grayscale, BitDepth::Eight),
            (ColorType::Grayscale, BitDepth::Sixteen),
            (ColorType::GrayscaleAlpha, BitDepth::Eight),
            (ColorType::Rgb, BitDepth::Sixteen),
            (ColorType::Rgba, BitDepth::Eight),
            (ColorType::Indexed, BitDepth::Eight),
        ] {
            let n = normalise(&png_of(color, depth, 0x80))
                .unwrap_or_else(|e| panic!("{color:?} {depth:?}: {e}"));
            let p = pixel(&n.large, 230, 230);
            assert_eq!(&p[..3], &[0x80, 0x80, 0x80], "{color:?} {depth:?}");
        }
    }

    #[test]
    fn a_huge_declared_size_is_refused_before_decoding() {
        let t = std::time::Instant::now();
        assert_eq!(
            normalise(&fixture("huge-header.png")),
            Err(AvatarError::Dimensions)
        );
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
    }

    #[test]
    fn a_jpeg_header_is_read_without_decoding() {
        // Start of image, an EXIF segment in big-endian order saying "turn left", then a frame
        // header declaring 65000 by 300.
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        tiff.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&app1);
        jpeg.extend_from_slice(&[0xFF, 0xC2, 0, 11, 8, 0x01, 0x2C, 0xFD, 0xE8, 1, 1, 0x11, 0]);
        assert_eq!(
            jpeg_header(&jpeg),
            Ok(JpegHeader {
                width: 65000,
                height: 300,
                orientation: 8
            })
        );
        let t = std::time::Instant::now();
        assert_eq!(normalise(&jpeg), Err(AvatarError::Dimensions));
        assert!(t.elapsed().as_millis() < 50, "{:?}", t.elapsed());
        // A file that ends inside a segment.
        assert_eq!(jpeg_header(&jpeg[..12]), Err(AvatarError::Decode));
    }

    #[test]
    fn broken_and_foreign_files_are_refused() {
        assert_eq!(
            normalise(&fixture("truncated.jpg")),
            Err(AvatarError::Decode)
        );
        assert_eq!(
            normalise(&fixture("animated.gif")),
            Err(AvatarError::Format)
        );
        assert_eq!(normalise(b""), Err(AvatarError::Format));
        let mut big = fixture("square.png");
        big.resize(MAX_BYTES + 1, 0);
        assert_eq!(normalise(&big), Err(AvatarError::TooLarge));
    }

    #[test]
    fn errors_say_what_to_do() {
        assert_eq!(
            AvatarError::TooLarge.to_string(),
            "The image is larger than 2 MB."
        );
        assert_eq!(
            AvatarError::Format.to_string(),
            "Upload a PNG or JPEG image."
        );
        assert_eq!(
            AvatarError::Dimensions.to_string(),
            "The image is larger than 6000 by 6000 pixels."
        );
        assert_eq!(
            AvatarError::Decode.to_string(),
            "The image could not be read."
        );
    }
}
