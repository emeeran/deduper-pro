//! Video similarity: duration plus pHash of 10 frames at fixed positions, decoded by FFmpeg at 32x32.
use super::hashing::{hamming, phash_32};
use super::tools;
use crate::model::{MediaInfo, Thresholds};
use std::path::Path;
use std::process::Command;

pub const FRAMES: usize = 10;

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

pub fn fingerprint(path: &Path) -> Result<(VideoPrint, MediaInfo), String> {
    let ffmpeg = tools::ffmpeg().ok_or("ffmpeg not installed")?;
    let (duration, w, h, br) = probe(path).ok_or("could not read video duration")?;
    let mut frames = Vec::with_capacity(FRAMES);
    for i in 0..FRAMES {
        let t = duration * (0.05 + 0.1 * i as f32);
        let out = Command::new(ffmpeg)
            .args(["-v", "error", "-nostdin", "-threads", "1", "-ss", &format!("{:.3}", t), "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", "scale=32:32:flags=area,format=gray", "-f", "rawvideo", "-"])
            .output()
            .map_err(|e| e.to_string())?;
        if out.stdout.len() == 1024 {
            frames.push(phash_32(&out.stdout));
        }
    }
    if frames.len() < FRAMES / 2 {
        return Err("could not decode frames".into());
    }
    let media = MediaInfo { width: Some(w), height: Some(h), duration_s: Some(duration), bitrate_kbps: Some(br), ..Default::default() };
    Ok((VideoPrint { duration, frames }, media))
}

pub fn cluster(items: &[(usize, VideoPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].1.duration.partial_cmp(&items[b].1.duration).unwrap_or(std::cmp::Ordering::Equal));
    let mut dsu = super::hashing::Dsu::new(items.len());
    let mut worst = vec![100u8; items.len()];
    for (pos, &a) in order.iter().enumerate() {
        let pa = &items[a].1;
        for &b in &order[pos + 1..] {
            let pb = &items[b].1;
            if (pb.duration - pa.duration) / pa.duration.max(pb.duration).max(0.001) > th.video_duration_ratio {
                break;
            }
            let n = pa.frames.len().min(pb.frames.len());
            let matched = (0..n).filter(|&i| hamming(pa.frames[i], pb.frames[i]) <= th.video_frame_distance).count();
            let need = (th.video_frames as usize * n).div_ceil(FRAMES);
            if matched >= need {
                dsu.union(a, b);
                let s = (matched * 100 / n.max(1)) as u8;
                worst[a] = worst[a].min(s);
                worst[b] = worst[b].min(s);
            }
        }
    }
    dsu.clusters()
        .into_iter()
        .map(|c| {
            let w = c.iter().map(|&k| worst[k]).min().unwrap_or(100);
            (c.iter().map(|&k| items[k].0).collect(), w)
        })
        .collect()
}
