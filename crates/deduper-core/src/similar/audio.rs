//! Music similarity: Chromaprint fingerprints (via fpcalc) with a tag-based fallback.
use super::tools;
use crate::model::{MediaInfo, Thresholds};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::Accessor;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, Default)]
pub struct AudioPrint {
    pub duration: f32,
    pub fp: Vec<u32>,
    /// Normalized "artist|title" for the tag fallback.
    pub tag_key: String,
}

impl AudioPrint {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&self.duration.to_le_bytes());
        v.extend_from_slice(&(self.tag_key.len() as u32).to_le_bytes());
        v.extend_from_slice(self.tag_key.as_bytes());
        for x in &self.fp {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < 8 {
            return None;
        }
        let duration = f32::from_le_bytes(b[0..4].try_into().ok()?);
        let n = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
        let tag_key = String::from_utf8(b.get(8..8 + n)?.to_vec()).ok()?;
        let rest = &b[8 + n..];
        let fp = rest.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        Some(AudioPrint { duration, fp, tag_key })
    }
}

pub fn normalize(s: &str) -> String {
    let lower = s.to_lowercase();
    // Drop bracketed suffixes like "(Remastered 2011)" and punctuation.
    let mut out = String::new();
    let mut depth = 0;
    for c in lower.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 && c.is_alphanumeric() => out.push(c),
            _ if depth == 0 && c.is_whitespace() && !out.ends_with(' ') => out.push(' '),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn tags(path: &Path) -> (MediaInfo, String, f32) {
    let mut media = MediaInfo::default();
    let mut key = String::new();
    let mut dur = 0.0;
    if let Ok(tf) = lofty::read_from_path(path) {
        let props = tf.properties();
        dur = props.duration().as_secs_f32();
        media.duration_s = Some(dur);
        media.bitrate_kbps = props.audio_bitrate();
        let ext = crate::category::ext_lower(path);
        media.lossless = Some(matches!(ext.as_str(), "flac" | "wav" | "alac" | "aiff" | "aif" | "ape" | "wv"));
        if let Some(t) = tf.primary_tag().or_else(|| tf.first_tag()) {
            media.metadata_fields = t.item_count();
            media.title = t.title().map(|s| s.to_string());
            media.artist = t.artist().map(|s| s.to_string());
            if let (Some(a), Some(ti)) = (&media.artist, &media.title) {
                key = format!("{}|{}", normalize(a), normalize(ti));
            }
            // A MusicBrainz recording id names the exact recording: stronger than artist|title.
            if let Some(id) = t.get_string(&lofty::tag::ItemKey::MusicBrainzRecordingId) {
                let id = id.trim().to_lowercase();
                if id.len() >= 32 {
                    key = format!("mbid:{}", id);
                    media.mbid = Some(id);
                }
            }
        }
    }
    (media, key, dur)
}

pub fn fingerprint(path: &Path) -> Result<(AudioPrint, MediaInfo), String> {
    let (media, tag_key, mut duration) = tags(path);
    let mut fp = Vec::new();
    if let Some(fpcalc) = tools::fpcalc() {
        let out = Command::new(fpcalc).arg("-raw").arg("-length").arg("120").arg(path).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("FINGERPRINT=") {
                    fp = v.split(',').filter_map(|x| x.trim().parse::<i64>().ok()).map(|x| x as u32).collect();
                } else if let Some(v) = line.strip_prefix("DURATION=") {
                    if duration == 0.0 {
                        duration = v.trim().parse().unwrap_or(0.0);
                    }
                }
            }
        }
    }
    if fp.is_empty() && tag_key.is_empty() {
        return Err("no fingerprint or tags".into());
    }
    let mut media = media;
    media.duration_s = Some(duration);
    Ok((AudioPrint { duration, fp, tag_key }, media))
}

/// Similarity of two Chromaprint raw fingerprints (0..1), best over small time offsets.
pub fn fp_similarity(a: &[u32], b: &[u32]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut best = 0f32;
    // ~8 items per second; allow up to ~10 s of offset.
    for off in -80i32..=80 {
        let (sa, sb) = if off >= 0 { (off as usize, 0) } else { (0, (-off) as usize) };
        if sa >= a.len() || sb >= b.len() {
            continue;
        }
        let n = (a.len() - sa).min(b.len() - sb);
        if n < 40 {
            continue;
        }
        let bits: u32 = (0..n).map(|i| (a[sa + i] ^ b[sb + i]).count_ones()).sum();
        let sim = 1.0 - bits as f32 / (n as f32 * 32.0);
        if sim > best {
            best = sim;
        }
    }
    // Random fingerprints sit around 0.5; rescale so 0.5 -> 0 and 1.0 -> 1.
    ((best - 0.5) * 2.0).clamp(0.0, 1.0)
}

/// Whether a fingerprint says anything: silence and steady tones give a few values over and
/// over, and would match every other silent or steady track.
fn informative(fp: &[u32]) -> bool {
    let mut v = fp.to_vec();
    v.sort_unstable();
    v.dedup();
    v.len() >= 16.max(fp.len() / 10)
}

pub fn cluster(items: &[(usize, AudioPrint)], th: &Thresholds) -> Vec<(Vec<usize>, u8)> {
    use rayon::prelude::*;
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| items[a].1.duration.total_cmp(&items[b].1.duration));
    let useful: Vec<bool> = items.iter().map(|(_, p)| informative(&p.fp)).collect();
    let edges: Vec<(usize, usize, u8)> = (0..order.len())
        .into_par_iter()
        .flat_map_iter(|pos| {
            let a = order[pos];
            let pa = &items[a].1;
            let useful = &useful;
            order[pos + 1..]
                .iter()
                .take_while(move |&&b| items[b].1.duration - pa.duration <= th.audio_duration_s) // sorted by duration
                .filter_map(move |&b| {
                    let pb = &items[b].1;
                    let sim = if useful[a] && useful[b] {
                        fp_similarity(&pa.fp, &pb.fp)
                    } else if !pa.tag_key.is_empty() && pa.tag_key == pb.tag_key {
                        0.9
                    } else {
                        0.0
                    };
                    (sim >= th.audio_similarity).then(|| (a, b, (sim * 100.0).round() as u8))
                })
        })
        .collect();
    // Every member must match its group's centre directly (no chains of near-misses).
    super::hashing::star_clusters(items.len(), &edges).into_iter().map(|(c, s)| (c.iter().map(|&k| items[k].0).collect(), s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn print(duration: f32, fp: Vec<u32>, tag: &str) -> AudioPrint {
        AudioPrint { duration, fp, tag_key: tag.into() }
    }

    #[test]
    fn silent_tracks_do_not_match_each_other() {
        let th = Thresholds::default();
        let silence = vec![0x5555_5555u32; 900];
        let groups = cluster(&[(0, print(180.0, silence.clone(), "")), (1, print(181.0, silence, ""))], &th);
        assert!(groups.is_empty(), "{:?}", groups);
    }

    #[test]
    fn a_silent_track_still_matches_by_its_tags() {
        let th = Thresholds::default();
        let silence = vec![0u32; 900];
        let groups = cluster(&[(0, print(180.0, silence.clone(), "artist|intro")), (1, print(180.5, silence, "artist|intro"))], &th);
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn the_same_recording_matches() {
        let th = Thresholds::default();
        let fp: Vec<u32> = (0..900u32).map(|i| i.wrapping_mul(2_654_435_761)).collect();
        let groups = cluster(&[(0, print(200.0, fp.clone(), "")), (1, print(200.2, fp, ""))], &th);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].1, 100);
    }
}
