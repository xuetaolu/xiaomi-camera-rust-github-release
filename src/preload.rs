use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

const HEAD_PRIME_BYTES: u64 = 256 * 1024;
const MAX_MOOV_PRIME_BYTES: u64 = 32 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 128 * 1024;

#[derive(Clone)]
pub struct ReadAheadItem {
    pub path: PathBuf,
    pub duration_secs: f64,
    pub offset_secs: f64,
    pub warm_duration_secs: f64,
}

enum Command {
    Prime {
        generation: u64,
        items: Vec<ReadAheadItem>,
    },
}

/// Best-effort OS-cache warmup for clips that are about to be opened by mpv.
/// The worker is detached intentionally: an external disk can block a read for
/// an unbounded time, so application shutdown must never join this thread.
pub struct ReadAhead {
    sender: Sender<Command>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
}

impl ReadAhead {
    pub fn spawn() -> Option<Self> {
        let (sender, receiver) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_generation = Arc::clone(&generation);
        let worker_shutdown = Arc::clone(&shutdown);
        thread::Builder::new()
            .name("camera-file-read-ahead".to_string())
            .spawn(move || worker_loop(receiver, worker_generation, worker_shutdown))
            .ok()?;
        Some(Self {
            sender,
            generation,
            shutdown,
        })
    }

    /// Queues a new look-ahead plan without interrupting a file that is already
    /// being primed. This lets data continue warming as the playhead crosses a
    /// segment boundary.
    pub fn prime(&self, items: Vec<ReadAheadItem>) {
        if self.shutdown.load(Ordering::Relaxed) || items.is_empty() {
            return;
        }
        let generation = self.generation.load(Ordering::Acquire);
        let _ = self.sender.send(Command::Prime { generation, items });
    }

    /// Cancels work made obsolete by an explicit seek, pause, speed change, or
    /// view-mode change. Active reads notice this between small chunks.
    pub fn cancel(&self) {
        if self.shutdown.load(Ordering::Relaxed) {
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.sender.send(Command::Prime {
            generation,
            items: Vec::new(),
        });
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        // Dropping sender closes the channel. An active read checks the cancel
        // flags between small chunks; process exit reclaims any blocked OS read.
    }
}

struct MediaRange {
    path: PathBuf,
    start: u64,
    length: u64,
    already_cached: u64,
}

fn worker_loop(receiver: Receiver<Command>, generation: Arc<AtomicU64>, shutdown: Arc<AtomicBool>) {
    let mut buffer = vec![0_u8; READ_CHUNK_BYTES];
    while let Ok(mut command) = receiver.recv() {
        // Collapse queued seeks to the newest plan before touching the disk.
        while let Ok(newer) = receiver.try_recv() {
            command = newer;
        }

        let Command::Prime {
            generation: request_generation,
            items,
        } = command;
        if cancelled(request_generation, &generation, &shutdown) {
            continue;
        }
        prime_batch(
            items,
            request_generation,
            &generation,
            &shutdown,
            &mut buffer,
        );
    }
}

fn prime_batch(
    items: Vec<ReadAheadItem>,
    generation: u64,
    current_generation: &AtomicU64,
    shutdown: &AtomicBool,
    buffer: &mut [u8],
) {
    let mut media_ranges = Vec::new();

    // Open and warm every imminent file's headers/index first so one large clip
    // cannot leave the other lanes' MP4 metadata cold.
    for item in &items {
        if cancelled(generation, current_generation, shutdown) {
            return;
        }
        if let Some(range) =
            prime_header_and_index(item, generation, current_generation, shutdown, buffer)
        {
            media_ranges.push(range);
        }
    }

    // Then warm the compressed media range needed for the configured number of
    // real playback seconds. Its byte length is estimated from the file bitrate.
    for range in media_ranges {
        if cancelled(generation, current_generation, shutdown) {
            return;
        }
        let remaining = range.length.saturating_sub(range.already_cached);
        if remaining == 0 {
            continue;
        }
        if let Ok(mut file) = File::open(&range.path) {
            let _ = read_range(
                &mut file,
                range.start + range.already_cached,
                remaining,
                generation,
                current_generation,
                shutdown,
                buffer,
            );
        }
    }
}

fn prime_header_and_index(
    item: &ReadAheadItem,
    generation: u64,
    current_generation: &AtomicU64,
    shutdown: &AtomicBool,
    buffer: &mut [u8],
) -> Option<MediaRange> {
    let mut file = File::open(&item.path).ok()?;
    let file_size = file.metadata().ok()?.len();
    if file_size == 0 || cancelled(generation, current_generation, shutdown) {
        return None;
    }

    let head_len = HEAD_PRIME_BYTES.min(file_size);
    let _ = read_range(
        &mut file,
        0,
        head_len,
        generation,
        current_generation,
        shutdown,
        buffer,
    );
    if cancelled(generation, current_generation, shutdown) {
        return None;
    }
    if let Some((moov_start, moov_size)) = find_moov(
        &mut file,
        file_size,
        generation,
        current_generation,
        shutdown,
    ) {
        let _ = read_range(
            &mut file,
            moov_start,
            moov_size.min(MAX_MOOV_PRIME_BYTES),
            generation,
            current_generation,
            shutdown,
            buffer,
        );
    }

    let duration = item.duration_secs;
    if !duration.is_finite() || duration <= 0.0 {
        return None;
    }
    let offset = item.offset_secs.clamp(0.0, duration);
    let warm_end = (offset + item.warm_duration_secs.max(0.0)).min(duration);
    if warm_end <= offset {
        return None;
    }

    // Include a short keyframe margin before nonzero offsets. Camera MP4s are
    // interleaved, so proportional file offsets approximate the required range.
    let warm_start = (offset - 2.0).max(0.0);
    let start = ((warm_start / duration) * file_size as f64).floor() as u64;
    let end = (((warm_end / duration) * file_size as f64).ceil() as u64).min(file_size);
    let length = end.saturating_sub(start);
    let already_cached = if start == 0 { head_len.min(length) } else { 0 };
    Some(MediaRange {
        path: item.path.clone(),
        start,
        length,
        already_cached,
    })
}

fn cancelled(generation: u64, current: &AtomicU64, shutdown: &AtomicBool) -> bool {
    shutdown.load(Ordering::Acquire) || current.load(Ordering::Acquire) != generation
}

fn find_moov(
    file: &mut File,
    file_size: u64,
    generation: u64,
    current_generation: &AtomicU64,
    shutdown: &AtomicBool,
) -> Option<(u64, u64)> {
    let mut offset = 0_u64;
    while offset.saturating_add(8) <= file_size {
        if cancelled(generation, current_generation, shutdown) {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut header = [0_u8; 16];
        file.read_exact(&mut header[..8]).ok()?;
        let mut atom_size = u32::from_be_bytes(header[..4].try_into().ok()?) as u64;
        let is_moov = &header[4..8] == b"moov";
        let mut header_size = 8_u64;
        if atom_size == 1 {
            if offset.saturating_add(16) > file_size {
                return None;
            }
            file.read_exact(&mut header[8..16]).ok()?;
            atom_size = u64::from_be_bytes(header[8..16].try_into().ok()?);
            header_size = 16;
        } else if atom_size == 0 {
            atom_size = file_size.saturating_sub(offset);
        }
        if atom_size < header_size || offset.saturating_add(atom_size) > file_size {
            return None;
        }
        if is_moov {
            return Some((offset, atom_size));
        }
        offset = offset.saturating_add(atom_size);
    }
    None
}

fn read_range(
    file: &mut File,
    start: u64,
    length: u64,
    generation: u64,
    current_generation: &AtomicU64,
    shutdown: &AtomicBool,
    buffer: &mut [u8],
) -> std::io::Result<()> {
    if cancelled(generation, current_generation, shutdown) {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = length;
    while remaining > 0 && !cancelled(generation, current_generation, shutdown) {
        let amount = remaining.min(buffer.len() as u64) as usize;
        let bytes_read = file.read(&mut buffer[..amount])?;
        if bytes_read == 0 {
            break;
        }
        remaining -= bytes_read as u64;
    }
    Ok(())
}
