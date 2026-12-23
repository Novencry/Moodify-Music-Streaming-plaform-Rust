//! Portable Canvas MP4 -> NV12 frame decoding (non-Windows).
//! Parses the first H.264 video track's sample table and decodes it with the
//! pure-Rust H.264 decoder, then crops/scales each frame into loop texture size.
use super::Arc;
use rust_h264::decoder::OrderedDecoder;
use rust_h264::nal::{parse_avcc, parse_avcc_config};

struct VideoTrack {
    timescale: u32,
    /// Seconds between display frames when every sample has the same duration.
    frame_step: Option<f64>,
    avcc: Vec<u8>,
    samples: Vec<Sample>,
}

struct Sample {
    offset: usize,
    size: usize,
    pts: i64,
}

#[derive(Clone, Copy)]
struct BoxRef {
    payload: usize,
    end: usize,
}

fn child(data: &[u8], start: usize, end: usize, kind: &[u8; 4]) -> Option<BoxRef> {
    let mut at = start;
    while at.checked_add(8)? <= end {
        let size32 = u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as u64;
        let tag = data.get(at + 4..at + 8)?;
        let (header, size) = if size32 == 1 {
            let size64 = u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?);
            (16usize, size64)
        } else if size32 == 0 {
            (8usize, (end - at) as u64)
        } else {
            (8usize, size32)
        };
        let size = usize::try_from(size).ok()?;
        if size < header || at.checked_add(size)? > end {
            return None;
        }
        if tag == kind {
            return Some(BoxRef {
                payload: at + header,
                end: at + size,
            });
        }
        at += size;
    }
    None
}

fn path(data: &[u8], range: (usize, usize), names: &[&[u8; 4]]) -> Option<BoxRef> {
    let mut out = BoxRef {
        payload: range.0,
        end: range.1,
    };
    for name in names {
        out = child(data, out.payload, out.end, name)?;
    }
    Some(out)
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn read_u64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn video_track(data: &[u8]) -> Option<VideoTrack> {
    let moov = child(data, 0, data.len(), b"moov")?;
    let mut at = moov.payload;
    while at < moov.end {
        let size32 = read_u32(data, at)? as u64;
        let tag = data.get(at + 4..at + 8)?;
        let (header, size) = if size32 == 1 {
            (16usize, read_u64(data, at + 8)?)
        } else if size32 == 0 {
            (8usize, (moov.end - at) as u64)
        } else {
            (8usize, size32)
        };
        let size = usize::try_from(size).ok()?;
        if size < header || at.checked_add(size)? > moov.end {
            return None;
        }
        if tag == b"trak" {
            let payload = at + header;
            let end = at + size;
            if let Some(track) = parse_track(data, payload, end) {
                return Some(track);
            }
        }
        at += size;
    }
    None
}

fn parse_track(data: &[u8], start: usize, end: usize) -> Option<VideoTrack> {
    let mdia = child(data, start, end, b"mdia")?;
    let hdlr = child(data, mdia.payload, mdia.end, b"hdlr")?;
    if data.get(hdlr.payload + 8..hdlr.payload + 12)? != b"vide" {
        return None;
    }
    let mdhd = child(data, mdia.payload, mdia.end, b"mdhd")?;
    let version = *data.get(mdhd.payload)?;
    let timescale = read_u32(data, mdhd.payload + if version == 1 { 20 } else { 12 })?;
    if timescale == 0 {
        return None;
    }
    let stbl = path(data, (mdia.payload, mdia.end), &[b"minf", b"stbl"])?;
    let stsd = child(data, stbl.payload, stbl.end, b"stsd")?;
    let count = read_u32(data, stsd.payload + 4)? as usize;
    let mut entry_at = stsd.payload.checked_add(8)?;
    let mut avcc = None;
    for _ in 0..count {
        let size = read_u32(data, entry_at)? as usize;
        if size < 8 || entry_at.checked_add(size)? > stsd.end {
            return None;
        }
        let tag = data.get(entry_at + 4..entry_at + 8)?;
        if tag == b"avc1" || tag == b"avc3" {
            let entry_payload = entry_at + 8;
            let entry_end = entry_at + size;
            if size >= 86 {
                if let Some(config) = child(data, entry_payload + 78, entry_end, b"avcC") {
                    avcc = Some(data[config.payload..config.end].to_vec());
                    break;
                }
            }
        }
        entry_at += size;
    }
    let avcc = avcc?;

    let stsz = child(data, stbl.payload, stbl.end, b"stsz")?;
    let uniform = read_u32(data, stsz.payload + 4)? as usize;
    let sample_count = read_u32(data, stsz.payload + 8)? as usize;
    if sample_count == 0 || sample_count > 100_000 {
        return None;
    }
    let mut sizes = Vec::with_capacity(sample_count);
    if uniform != 0 {
        sizes.resize(sample_count, uniform);
    } else {
        let need = sample_count.checked_mul(4)?;
        if stsz.payload.checked_add(12)?.checked_add(need)? > stsz.end {
            return None;
        }
        for i in 0..sample_count {
            sizes.push(read_u32(data, stsz.payload + 12 + i * 4)? as usize);
        }
    }

    let stts = child(data, stbl.payload, stbl.end, b"stts")?;
    let stts_count = read_u32(data, stts.payload + 4)? as usize;
    let mut dts = Vec::with_capacity(sample_count);
    let mut cur = 0i64;
    let mut at = stts.payload.checked_add(8)?;
    for _ in 0..stts_count {
        let n = read_u32(data, at)? as usize;
        let delta = read_u32(data, at + 4)? as i64;
        at += 8;
        if dts.len().saturating_add(n) > sample_count {
            return None;
        }
        for _ in 0..n {
            dts.push(cur);
            cur = cur.checked_add(delta)?;
        }
    }
    if dts.len() != sample_count {
        return None;
    }

    let mut offsets = vec![0i64; sample_count];
    if let Some(ctts) = child(data, stbl.payload, stbl.end, b"ctts") {
        let version = *data.get(ctts.payload)?;
        let total = read_u32(data, ctts.payload + 4)? as usize;
        let mut at = ctts.payload.checked_add(8)?;
        let mut i = 0usize;
        for _ in 0..total {
            let n = read_u32(data, at)? as usize;
            let raw = read_u32(data, at + 4)?;
            at += 8;
            let off = if version == 1 {
                raw as i32 as i64
            } else {
                raw as i64
            };
            if i.saturating_add(n) > sample_count {
                return None;
            }
            for _ in 0..n {
                offsets[i] = off;
                i += 1;
            }
        }
        if i != sample_count {
            return None;
        }
    }

    let stsc = child(data, stbl.payload, stbl.end, b"stsc")?;
    let stsc_count = read_u32(data, stsc.payload + 4)? as usize;
    let mut chunks = Vec::with_capacity(stsc_count);
    let mut at = stsc.payload.checked_add(8)?;
    for _ in 0..stsc_count {
        chunks.push((read_u32(data, at)?, read_u32(data, at + 4)? as usize));
        at += 12;
    }
    let (stco, wide) = match child(data, stbl.payload, stbl.end, b"stco") {
        Some(b) => (b, false),
        None => (child(data, stbl.payload, stbl.end, b"co64")?, true),
    };
    let chunk_count = read_u32(data, stco.payload + 4)? as usize;
    let mut chunk_offsets = Vec::with_capacity(chunk_count);
    let mut at = stco.payload.checked_add(8)?;
    for _ in 0..chunk_count {
        let off = if wide {
            read_u64(data, at)?
        } else {
            read_u32(data, at)? as u64
        };
        chunk_offsets.push(usize::try_from(off).ok()?);
        at += if wide { 8 } else { 4 };
    }

    let mut samples = Vec::with_capacity(sample_count);
    let mut sample_i = 0usize;
    let mut chunk_i = 0usize;
    for (chunk, &chunk_start) in chunk_offsets.iter().enumerate() {
        let n = (chunk + 1) as u32;
        while chunk_i + 1 < chunks.len() && chunks[chunk_i + 1].0 <= n {
            chunk_i += 1;
        }
        if chunks.is_empty() || chunks[chunk_i].0 > n {
            return None;
        }
        let per_chunk = chunks[chunk_i].1;
        let mut off = chunk_start;
        for _ in 0..per_chunk {
            if sample_i >= sample_count {
                break;
            }
            let size = sizes[sample_i];
            if size > 0 {
                let end = off.checked_add(size)?;
                if end > data.len() {
                    return None;
                }
                samples.push(Sample {
                    offset: off,
                    size,
                    pts: dts[sample_i].checked_add(offsets[sample_i])?,
                });
            }
            off = off.checked_add(size)?;
            sample_i += 1;
        }
    }
    if sample_i != sample_count {
        return None;
    }
    let frame_step = if dts.len() > 1 && dts[1] > dts[0] {
        let step = dts[1] - dts[0];
        dts.windows(2)
            .all(|w| w[1] - w[0] == step)
            .then_some(step as f64 / timescale as f64)
    } else {
        None
    };
    Some(VideoTrack {
        timescale,
        frame_step,
        avcc,
        samples,
    })
}

fn sample_value(frame: &rust_h264::decoder::Frame, plane: &[u8], i: usize) -> u8 {
    if frame.bit_depth > 8 {
        (frame.sample(plane, i) >> 2).min(255) as u8
    } else {
        plane[i]
    }
}

fn scale(frame: &rust_h264::decoder::Frame, vw: usize, vh: usize) -> Option<Vec<u8>> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let cw = frame.chroma_width() as usize;
    let ch = frame.chroma_height() as usize;
    if w == 0 || h == 0 || vw == 0 || vh == 0 || vw % 2 != 0 || vh % 2 != 0 {
        return None;
    }
    let expected = if frame.bit_depth > 8 { 2 } else { 1 };
    if frame.y.len() < w * h * expected
        || frame.u.len() < cw * ch * expected
        || frame.v.len() < cw * ch * expected
        || cw == 0
        || ch == 0
    {
        return None;
    }
    let cw_pic = w.min(h * vw / vh) & !1;
    let ch_pic = h.min(w * vh / vw) & !1;
    if cw_pic < 2 || ch_pic < 2 {
        return None;
    }
    let ox = ((w - cw_pic) / 2) & !1;
    let oy = ((h - ch_pic) / 2) & !1;
    let shift_y = if ch * 2 <= h { 1 } else { 0 };
    let mut out = vec![0u8; vw * vh * 3 / 2];
    for y in 0..vh {
        let sy = oy + y * ch_pic / vh;
        if sy >= h {
            return None;
        }
        let cy = (sy >> shift_y).min(ch - 1);
        for x in 0..vw {
            let sx = ox + x * cw_pic / vw;
            if sx >= w {
                return None;
            }
            out[y * vw + x] = sample_value(frame, &frame.y, sy * w + sx);
            if (x | y) & 1 == 0 {
                let cx = (sx >> 1).min(cw - 1);
                let uv = vw * vh + (y / 2) * vw + x;
                out[uv] = sample_value(frame, &frame.u, cy * cw + cx);
                out[uv + 1] = sample_value(frame, &frame.v, cy * cw + cx);
            }
        }
    }
    Some(out)
}

fn push_frame(
    frames: &mut Vec<Arc<Vec<u8>>>,
    index: usize,
    frame: &rust_h264::decoder::Frame,
    vw: usize,
    vh: usize,
) -> Option<bool> {
    if index >= 180 {
        return Some(true);
    }
    if index < frames.len() {
        return Some(false);
    }
    let arc = Arc::new(scale(frame, vw, vh)?);
    while frames.len() < index {
        frames.push(frames.last().cloned().unwrap_or_else(|| arc.clone()));
    }
    frames.push(arc);
    Some(false)
}

pub fn decode(mp4: &[u8], vw: usize, vh: usize, fps: f64) -> Option<Vec<Arc<Vec<u8>>>> {
    let track = video_track(mp4)?;
    let config = parse_avcc_config(&track.avcc).ok()?;
    let mut frames: Vec<Arc<Vec<u8>>> = Vec::new();
    if let Some(step) = track.frame_step {
        use rust_h264::threading::ThreadedDecoder;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8);
        let mut decoder = ThreadedDecoder::new(threads);
        for nal in config.sps_nals.iter().chain(config.pps_nals.iter()) {
            let _ = decoder.decode_nal(nal).ok()?;
        }
        let mut shown = 0usize;
        let index = |k: usize| (k as f64 * step * fps).round() as usize;
        for sample in &track.samples {
            let data = mp4.get(sample.offset..sample.offset + sample.size)?;
            for nal in parse_avcc(data, config.length_size) {
                for frame in decoder.decode_nal(&nal).ok()? {
                    if push_frame(&mut frames, index(shown), &frame, vw, vh)? {
                        return Some(frames);
                    }
                    shown += 1;
                }
            }
        }
        for frame in decoder.flush() {
            if push_frame(&mut frames, index(shown), &frame, vw, vh)? {
                return Some(frames);
            }
            shown += 1;
        }
        return (!frames.is_empty()).then_some(frames);
    }
    let mut decoder: OrderedDecoder<i64> = OrderedDecoder::new();
    for nal in config.sps_nals.iter().chain(config.pps_nals.iter()) {
        let _ = decoder.decode_nal_with_meta(nal, 0).ok()?;
    }
    let mut base: Option<i64> = None;
    let accept = |frame: &rust_h264::decoder::Frame,
                  pts: i64,
                  frames: &mut Vec<Arc<Vec<u8>>>,
                  base: &mut Option<i64>| {
        let start = *base.get_or_insert(pts);
        let elapsed = pts.saturating_sub(start) as f64 / track.timescale as f64;
        push_frame(
            frames,
            (elapsed * fps).round().max(0.0) as usize,
            frame,
            vw,
            vh,
        )
    };
    for sample in &track.samples {
        let data = mp4.get(sample.offset..sample.offset + sample.size)?;
        for nal in parse_avcc(data, config.length_size) {
            for (frame, pts) in decoder.decode_nal_with_meta(&nal, sample.pts).ok()? {
                if accept(&frame, pts, &mut frames, &mut base)? {
                    return Some(frames);
                }
            }
        }
    }
    for (frame, pts) in decoder.flush_with_meta() {
        if accept(&frame, pts, &mut frames, &mut base)? {
            return Some(frames);
        }
    }
    (!frames.is_empty()).then_some(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_canvas_mp4_to_nv12_frames() {
        let mp4 = include_bytes!("../tests/fixtures/canvas_tiny.mp4");
        let frames = decode(mp4, 288, 512, 20.).expect("decode");
        assert!((12..=20).contains(&frames.len()), "{}", frames.len());
        assert_eq!(frames[0].len(), 288 * 512 * 3 / 2);
        assert!(frames.iter().any(|f| f != &frames[0]));
    }

    #[test]
    fn rejects_malformed_canvas() {
        assert!(decode(&[], 288, 512, 20.).is_none());
        assert!(decode(b"not an mp4", 288, 512, 20.).is_none());
        let mut short = include_bytes!("../tests/fixtures/canvas_tiny.mp4").to_vec();
        short.truncate(200);
        assert!(decode(&short, 288, 512, 20.).is_none());
    }
}
