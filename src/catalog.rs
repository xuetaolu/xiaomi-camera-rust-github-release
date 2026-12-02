use anyhow::{Context, Result};
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Segment {
    pub path: PathBuf,
    pub camera: String,
    pub lane: usize,
    pub channel: u8,
    pub start: NaiveDateTime,
    pub duration_secs: f64,
    pub size: u64,
    pub modified_secs: u64,
}

impl Segment {
    pub fn end(&self) -> NaiveDateTime {
        self.start + Duration::milliseconds((self.duration_secs.max(0.001) * 1000.0).round() as i64)
    }
}

pub struct Catalog {
    pub cameras: [Option<String>; 2],
    pub lanes: [Vec<Segment>; 4],
    pub warnings: Vec<String>,
}

impl Catalog {
    pub fn latest_date(&self) -> Option<NaiveDate> {
        self.lanes
            .iter()
            .flat_map(|lane| lane.iter().map(|segment| segment.start.date()))
            .max()
    }

    pub fn segment_at(&self, lane: usize, at: NaiveDateTime) -> Option<&Segment> {
        self.lanes[lane]
            .iter()
            .filter(|segment| segment.start <= at && at < segment.end())
            .max_by_key(|segment| segment.start)
    }

    pub fn lane_label(&self, lane: usize) -> String {
        let camera = self
            .cameras
            .get(lane / 2)
            .and_then(Option::as_deref)
            .unwrap_or("未找到摄像头");
        format!("{camera} · CH{}", lane % 2)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Cache {
    root: String,
    files: HashMap<String, CacheEntry>,
}

#[derive(Clone, Deserialize, Serialize)]
struct CacheEntry {
    size: u64,
    modified_secs: u64,
    duration_secs: f64,
}

pub fn scan(root: &Path, cache_path: &Path) -> Result<Catalog> {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root_key = root.to_string_lossy().to_string();
    let old_cache = fs::read(cache_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Cache>(&bytes).ok())
        .filter(|cache| cache.root == root_key)
        .unwrap_or_default();

    let mut camera_dirs = fs::read_dir(&root)
        .with_context(|| format!("无法读取录像目录 {}", root.display()))?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let is_dir = entry.file_type().ok()?.is_dir();
            let name = entry.file_name().to_string_lossy().into_owned();
            (is_dir && name.to_ascii_lowercase().starts_with("xiaomicamera"))
                .then_some((name, entry.path()))
        })
        .collect::<Vec<_>>();
    camera_dirs.sort_by_key(|directory| directory.0.to_lowercase());
    camera_dirs.truncate(2);

    let mut cameras = [None, None];
    let mut lanes: [Vec<Segment>; 4] = std::array::from_fn(|_| Vec::new());
    let mut next_cache = Cache {
        root: root_key,
        files: HashMap::new(),
    };
    let mut seen = HashSet::new();
    let mut warnings = Vec::new();

    for (camera_index, (camera_name, camera_dir)) in camera_dirs.iter().enumerate() {
        cameras[camera_index] = Some(camera_name.clone());
        for channel in 0..=1_u8 {
            let lane = camera_index * 2 + channel as usize;
            let channel_dir = camera_dir.join(channel.to_string());
            let entries = match fs::read_dir(&channel_dir) {
                Ok(entries) => entries,
                Err(error) => {
                    warnings.push(format!("{camera_name}/CH{channel}: {error}"));
                    continue;
                }
            };
            for entry in entries.filter_map(std::result::Result::ok) {
                let path = entry.path();
                if !path.is_file()
                    || path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_none_or(|ext| !ext.eq_ignore_ascii_case("mp4"))
                {
                    continue;
                }
                let Some(start) = parse_start(&path) else {
                    continue;
                };
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        warnings.push(format!(
                            "读取文件元数据失败：{} ({error})",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                        continue;
                    }
                };
                let size = metadata.len();
                let modified_secs = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or_default();
                let key = path.to_string_lossy().to_string();
                seen.insert(key.clone());
                let cached = old_cache
                    .files
                    .get(&key)
                    .filter(|entry| entry.size == size && entry.modified_secs == modified_secs);
                let named_duration = filename_duration(&path, start).filter(|duration| {
                    duration.is_finite() && *duration > 0.0 && *duration <= 3_600.0
                });
                let cached_duration = cached.map(|entry| entry.duration_secs).filter(|duration| {
                    duration.is_finite() && *duration > 0.0 && *duration < 86_400.0
                });
                let duration_secs = cached_duration
                    .or(named_duration)
                    .or_else(|| {
                        read_mp4_duration(&path).filter(|duration| {
                            duration.is_finite() && *duration > 0.0 && *duration < 86_400.0
                        })
                    })
                    .unwrap_or(900.0);

                next_cache.files.insert(
                    key,
                    CacheEntry {
                        size,
                        modified_secs,
                        duration_secs,
                    },
                );
                lanes[lane].push(Segment {
                    path,
                    camera: camera_name.clone(),
                    lane,
                    channel,
                    start,
                    duration_secs,
                    size,
                    modified_secs,
                });
            }
            lanes[lane].sort_by_key(|segment| segment.start);
        }
    }
    next_cache.files.retain(|path, _| seen.contains(path));

    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent).context("创建索引缓存目录失败")?;
    }
    let bytes = serde_json::to_vec(&next_cache).context("编码索引缓存失败")?;
    let temporary = cache_path.with_extension("json.tmp");
    fs::write(&temporary, bytes).context("写入索引缓存失败")?;
    fs::rename(&temporary, cache_path).context("保存索引缓存失败")?;

    if camera_dirs.is_empty() {
        warnings.push("没有找到 XiaomiCamera_* 摄像头目录。".to_string());
    }
    Ok(Catalog {
        cameras,
        lanes,
        warnings,
    })
}

fn parse_start(path: &Path) -> Option<NaiveDateTime> {
    let stem = path.file_stem()?.to_string_lossy();
    stem.split(|character: char| !character.is_ascii_digit())
        .filter(|part| part.len() == 14)
        .find_map(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok())
}

fn filename_duration(path: &Path, start: NaiveDateTime) -> Option<f64> {
    let stem = path.file_stem()?.to_string_lossy();
    let stamps = stem
        .split(|character: char| !character.is_ascii_digit())
        .filter(|part| part.len() == 14)
        .filter_map(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok())
        .collect::<Vec<_>>();
    let end = *stamps.get(1)?;
    let duration = (end - start).num_milliseconds() as f64 / 1000.0;
    (duration > 0.0).then_some(duration)
}

fn read_mp4_duration(path: &Path) -> Option<f64> {
    let mut file = File::open(path).ok()?;
    let file_size = file.metadata().ok()?.len();
    let mut cursor = 0_u64;
    while cursor.saturating_add(8) <= file_size {
        file.seek(SeekFrom::Start(cursor)).ok()?;
        let mut header = [0_u8; 8];
        file.read_exact(&mut header).ok()?;
        let mut atom_size = u32::from_be_bytes(header[0..4].try_into().ok()?) as u64;
        let atom_kind = &header[4..8];
        let mut header_size = 8_u64;
        if atom_size == 1 {
            let mut extended = [0_u8; 8];
            file.read_exact(&mut extended).ok()?;
            atom_size = u64::from_be_bytes(extended);
            header_size = 16;
        } else if atom_size == 0 {
            atom_size = file_size.saturating_sub(cursor);
        }
        if atom_size < header_size || cursor.saturating_add(atom_size) > file_size {
            return None;
        }
        if atom_kind == b"moov" {
            return read_mvhd(&mut file, cursor + header_size, cursor + atom_size);
        }
        cursor = cursor.saturating_add(atom_size);
    }
    None
}

fn read_mvhd(file: &mut File, mut cursor: u64, moov_end: u64) -> Option<f64> {
    while cursor.saturating_add(8) <= moov_end {
        file.seek(SeekFrom::Start(cursor)).ok()?;
        let mut header = [0_u8; 8];
        file.read_exact(&mut header).ok()?;
        let mut atom_size = u32::from_be_bytes(header[0..4].try_into().ok()?) as u64;
        let atom_kind = &header[4..8];
        let mut header_size = 8_u64;
        if atom_size == 1 {
            let mut extended = [0_u8; 8];
            file.read_exact(&mut extended).ok()?;
            atom_size = u64::from_be_bytes(extended);
            header_size = 16;
        }
        if atom_size < header_size || cursor.saturating_add(atom_size) > moov_end {
            return None;
        }
        if atom_kind == b"mvhd" {
            let payload = cursor + header_size;
            file.seek(SeekFrom::Start(payload)).ok()?;
            let mut version = [0_u8; 1];
            file.read_exact(&mut version).ok()?;
            file.seek(SeekFrom::Start(payload + 4)).ok()?;
            if version[0] == 1 {
                file.seek(SeekFrom::Current(16)).ok()?;
                let timescale = read_u32(file)? as f64;
                let duration = read_u64(file)? as f64;
                return (timescale > 0.0).then_some(duration / timescale);
            }
            file.seek(SeekFrom::Current(8)).ok()?;
            let timescale = read_u32(file)? as f64;
            let duration = read_u32(file)? as f64;
            return (timescale > 0.0).then_some(duration / timescale);
        }
        cursor = cursor.saturating_add(atom_size);
    }
    None
}

fn read_u32(file: &mut File) -> Option<u32> {
    let mut bytes = [0_u8; 4];
    file.read_exact(&mut bytes).ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_u64(file: &mut File) -> Option<u64> {
    let mut bytes = [0_u8; 8];
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::{filename_duration, parse_start};
    use std::path::Path;

    #[test]
    fn parses_the_first_valid_fourteen_digit_timestamp() {
        let path = Path::new("00_20240101090000_20240101091934.mp4");

        let start = parse_start(path).expect("valid start timestamp");

        assert_eq!(
            start.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2024-01-01 09:00:00"
        );
    }

    #[test]
    fn derives_clip_duration_across_midnight() {
        let path = Path::new("00_20240101235950_20240102000015.mp4");
        let start = parse_start(path).expect("valid start timestamp");

        assert_eq!(filename_duration(path, start), Some(25.0));
    }

    #[test]
    fn rejects_invalid_or_non_positive_filename_durations() {
        let invalid_date = Path::new("00_20260230090000_20260230090100.mp4");
        assert!(parse_start(invalid_date).is_none());

        let reversed = Path::new("00_20240101090100_20240101090000.mp4");
        let start = parse_start(reversed).expect("valid start timestamp");
        assert!(filename_duration(reversed, start).is_none());
    }
}
