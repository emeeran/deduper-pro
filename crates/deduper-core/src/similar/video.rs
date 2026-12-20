//! Video similarity: duration plus pHash of 10 frames at fixed positions, decoded by FFmpeg at 32x32.
use super::hashing::{hamming, phash_32};
use super::tools;
use crate::model::{MediaInfo, Thresholds};
use std::path::Path;
use std::process::Command;

pub const FRAMES: usize = 10;

/// A frame that could not be decoded or shows nothing (a black screen, a fade): not compared.
pub const NO_FRAME: u64 = u64::MAX;

/// Frames compared in both videos before two videos can match.
const MIN_FRAMES: usize = FRAMES / 2;

/// Hash of a 32x32 grey frame, or `NO_FRAME` when it is nearly one flat shade: every black
/// screen hashes alike, so such frames would match across unrelated videos.
fn frame_hash(px: &[u8]) -> u64 {
    let mean = px.iter().map(|&p| p as f32).sum::<f32>() / px.len() as f32;
    let var = px.iter().map(|&p| (p as f32 - mean).powi(2)).sum::<f32>() / px.len() as f32;
    if var < 9.0 {
        NO_FRAME
    } else {
        phash_32(px)
    }
}

#[derive(Clone, Debug)]
pub struct VideoPrint {
    pub duration: f32,
    pub frames: Vec<u64>,
}

impl VideoPrint {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = self.duration.to_le_bytes().to_vec();
        for f in &self.frames {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < 4 || !(b.len() - 4).is_multiple_of(8) {
            return None;
        }
        Some(VideoPrint {
            duration: f32::from_le_bytes(b[0..4].try_into().ok()?),
            frames: b[4..].as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect(),
        })
    }
}

fn probe(path: &Path) -> Option<(f32, u32, u32, u32)> {
    let out = Command::new(tools::ffprobe()?)
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height:format=duration,bit_rate", "-of", "default=nw=1"])
        .arg(path)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut d, mut w, mut h, mut br) = (0f32, 0u32, 0u32, 0u32);
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "duration" => d = v.parse().unwrap_or(0.0),
                "width" => w = v.parse().unwrap_or(0),
                "height" => h = v.parse().unwrap_or(0),
                "bit_rate" => br = v.parse::<u64>().map(|b| (b / 1000) as u32).unwrap_or(0),
                _ => {}
            }
        }
    }
    (d > 0.0).then_some((d, w, h, br))
}

/// Extra memory allowed for decoding several frames in one FFmpeg call: every position past the
/// first opens a decoder of its own, 7 to 35 bytes per pixel as measured (HEVC the most).
const BATCH_BUDGET: u64 = 48_000_000;
const BYTES_PER_PIXEL: u64 = 36;

/// Positions decoded per FFmpeg call for a `w` x `h` video: all of them for small videos, one at
/// a time from about 1080p up (unknown sizes too), so a video never takes much more memory than
/// one call does.
fn per_call(w: u32, h: u32) -> usize {
    let px = w as u64 * h as u64;
    if px == 0 {
        return 1;
    }
    (1 + BATCH_BUDGET / (px * BYTES_PER_PIXEL)).min(FRAMES as u64) as usize
}

/// One 32x32 grey frame per time in `times`, in order (1024 bytes each), from one FFmpeg call;
/// `None` when the call did not give exactly one frame per time.
fn grab(ffmpeg: &Path, path: &Path, times: &[f32]) -> Result<Option<Vec<u8>>, String> {
    const SCALE: &str = "scale=32:32:flags=area,format=gray";
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    for t in times {
        cmd.args(["-threads", "1", "-ss", &format!("{:.3}", t), "-i"]).arg(path);
    }
    if times.len() == 1 {
        cmd.args(["-frames:v", "1", "-vf", SCALE]);
    } else {
        // The first frame at each position, joined in order. Passthrough keeps FFmpeg from
        // adding or dropping frames to hold a frame rate.
        let mut graph = String::new();
        for i in 0..times.len() {
            graph.push_str(&format!("[{i}:v:0]trim=end_frame=1,{SCALE},setsar=1[v{i}];"));
        }
        for i in 0..times.len() {
            graph.push_str(&format!("[v{i}]"));
        }
        graph.push_str(&format!("concat=n={}:v=1:a=0[out]", times.len()));
        cmd.args(["-filter_complex_threads", "1", "-filter_complex", &graph, "-map", "[out]", "-fps_mode", "passthrough"]);
    }
    let out = cmd.args(["-f", "rawvideo", "-"]).output().map_err(|e| e.to_string())?;
    Ok((out.stdout.len() == 1024 * times.len()).then_some(out.stdout))
}

pub fn fingerprint(path: &Path) -> Result<(VideoPrint, MediaInfo), String> {
    let ffmpeg = tools::ffmpeg().ok_or("ffmpeg not installed")?;
    let (duration, w, h, br) = probe(path).ok_or("could not read video duration")?;
    let times: Vec<f32> = (0..FRAMES).map(|i| duration * (0.05 + 0.1 * i as f32)).collect();
    let calls = FRAMES.div_ceil(per_call(w, h));
    let mut frames = Vec::with_capacity(FRAMES);
    for chunk in times.chunks(FRAMES.div_ceil(calls)) {
        if chunk.len() > 1 {
            if let Some(px) = grab(ffmpeg, path, chunk)? {
                frames.extend(px.chunks(1024).map(frame_hash));
                continue;
            }
        }
        // One at a time: a frame that did not decode keeps its slot, so frame i is compared
        // with frame i.
        for &t in chunk {
            frames.push(grab(ffmpeg, path, &[t])?.map_or(NO_FRAME, |px| frame_hash(&px)));
        }
    }
    if frames.iter().filter(|&&f| f != NO_FRAME).count() < MIN_FRAMES {
        return Err("too few frames could be decoded, or the video is mostly blank".into());
    }
    let media = MediaInfo { width: Some(w), height: Some(h), duration_s: Some(duration), bitrate_kbps: Some(br), ..Default::default() };
    Ok((VideoPrint { duration, frames }, media))
}

pub fn cluster(items: &[(usize, VideoPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
    use rayon::prelude::*;
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].1.duration.total_cmp(&items[b].1.duration));
    let edges: Vec<(usize, usize, u8)> = (0..order.len())
        .into_par_iter()
        .flat_map_iter(|pos| {
            let a = order[pos];
            let pa = &items[a].1;
            order[pos + 1..]
                .iter()
                .take_while(move |&&b| {
                    let pb = &items[b].1;
                    // Sorted by duration: nothing further can match.
                    (pb.duration - pa.duration) / pa.duration.max(pb.duration).max(0.001) <= th.video_duration_ratio
                })
                .filter_map(move |&b| similarity(pa, &items[b].1, th).map(|s| (a, b, s)))
        })
        .collect();
    // Every member must match its group's centre directly (no chains of near-misses).
    super::hashing::star_clusters(items.len(), &edges).into_iter().map(|(c, s)| (c.iter().map(|&k| items[k].0).collect(), s)).collect()
}

/// Share of matching frames (percent) when two videos match: frames compared only where both
/// have one, at least `MIN_FRAMES` of them, and `video_frames` in ten of those must match.
fn similarity(a: &VideoPrint, b: &VideoPrint, th: &Thresholds) -> Option<u8> {
    let both: Vec<(u64, u64)> = a.frames.iter().zip(&b.frames).filter(|(&x, &y)| x != NO_FRAME && y != NO_FRAME).map(|(&x, &y)| (x, y)).collect();
    if both.len() < MIN_FRAMES {
        return None;
    }
    let matched = both.iter().filter(|(x, y)| hamming(*x, *y) <= th.video_frame_distance).count();
    (matched >= (th.video_frames as usize * both.len()).div_ceil(FRAMES)).then(|| (matched * 100 / both.len()) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn print(duration: f32, frames: &[u64]) -> VideoPrint {
        VideoPrint { duration, frames: frames.to_vec() }
    }

    #[test]
    fn blank_frames_are_marked_and_never_compared() {
        assert_eq!(frame_hash(&[0u8; 1024]), NO_FRAME, "a black screen");
        assert_eq!(frame_hash(&[(0..1024).map(|i| (i % 2) as u8).collect::<Vec<_>>()].concat()), NO_FRAME, "sensor noise");
        let busy: Vec<u8> = (0..1024).map(|i| ((i * 37) % 251) as u8).collect();
        assert_ne!(frame_hash(&busy), NO_FRAME);
        // Two videos alike in only four real frames (the rest blank) do not match.
        let th = Thresholds::default();
        let a = print(60.0, &[1, 2, 3, 4, NO_FRAME, NO_FRAME, NO_FRAME, NO_FRAME, NO_FRAME, NO_FRAME]);
        assert_eq!(similarity(&a, &a, &th), None);
    }

    #[test]
    fn a_frame_that_failed_keeps_the_others_aligned() {
        let th = Thresholds::default();
        let frames: Vec<u64> = (0..10).map(|i| 0x0123_4567_89AB_CDEFu64.rotate_left(i * 7)).collect();
        let mut missing = frames.clone();
        missing[2] = NO_FRAME;
        assert_eq!(similarity(&print(60.0, &frames), &print(60.0, &missing), &th), Some(100));
    }

    #[test]
    fn small_videos_take_more_positions_per_call_and_large_ones_one() {
        assert_eq!(per_call(320, 240), FRAMES);
        assert_eq!(per_call(640, 360), 6);
        assert_eq!(per_call(960, 540), 3);
        assert_eq!(per_call(1280, 720), 2);
        assert_eq!(per_call(1920, 1080), 1);
        assert_eq!(per_call(3840, 2160), 1);
        assert_eq!(per_call(0, 0), 1);
        // Calls are balanced: 6 per call at 360p means two calls of five.
        assert_eq!(FRAMES.div_ceil(FRAMES.div_ceil(per_call(640, 360))), 5);
    }

    #[test]
    fn a_chain_of_near_matches_does_not_become_one_group() {
        // a~b, b~c, c~d each differ in two frames; a and d differ in six.
        let th = Thresholds::default();
        let base: Vec<u64> = (0..10).map(|i| 0x0F0F_0F0F_0F0F_0F0Fu64.rotate_left(i * 5)).collect();
        let flip = |n: usize| -> VideoPrint { print(60.0, &base.iter().enumerate().map(|(i, &f)| if i < n { !f } else { f }).collect::<Vec<_>>()) };
        let groups = cluster(&[(0, flip(0)), (1, flip(2)), (2, flip(4)), (3, flip(6))], &th);
        assert!(!groups.is_empty());
        assert!(groups.iter().all(|(g, _)| !(g.contains(&0) && g.contains(&3))), "{:?}", groups);
    }
}
