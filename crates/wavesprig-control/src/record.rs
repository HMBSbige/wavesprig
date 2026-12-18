//! 混音与逐流原始 WAV 使用同一采集范围。缺口补静音，移出范围的流收尾，再次选入时另起文件。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_capture::{RawCapture, RawEvent, Selection, WAV_HEADER_LEN, WavWriter};
use wavesprig_core::{EndpointId, StreamFormat};
use wavesprig_deploy::ports::PortError;
use wavesprig_session::endpoint_hub;
use wavesprig_shm::{qpc_frequency, qpc_now};
use wavesprig_win::io_error;

use crate::model::{RecordingError, RecordingProgress, RecordingState};

const RAW_POLL: Duration = Duration::from_millis(20);
/// 单个缺口最多补这么久的静音，防止异常的帧位置跳变写出巨大的文件。
const MAX_GAP: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct Stats {
    files: Vec<PathBuf>,
    bytes: u64,
    gaps: u64,
    error: Option<RecordingError>,
}

impl Stats {
    fn progress(&self, started: Instant) -> RecordingProgress {
        RecordingProgress {
            duration: started.elapsed(),
            bytes: self.bytes,
            gaps: self.gaps,
        }
    }
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Stats>>);

impl Shared {
    fn update<R>(&self, f: impl FnOnce(&mut Stats) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn add_file(&self, path: PathBuf) -> usize {
        self.update(|s| {
            s.files.push(path);
            s.bytes += WAV_HEADER_LEN;
            s.files.len() - 1
        })
    }

    fn write_error(&self, index: usize, error: &std::io::Error) -> RecordingError {
        #[expect(
            clippy::indexing_slicing,
            reason = "索引由 add_file 返回，所有写入线程退出前 files 只追加"
        )]
        self.update(|s| file_error("write", &s.files[index], error))
    }

    fn fail(&self, error: RecordingError) {
        self.update(|s| {
            s.error.get_or_insert(error);
        });
    }
}

struct Track {
    writer: WavWriter<BufWriter<File>>,
    index: usize,
    bytes_per_frame: u64,
    rate: u32,
}

impl Track {
    fn create(
        shared: &Shared,
        path: PathBuf,
        format: StreamFormat,
    ) -> Result<Self, RecordingError> {
        let file = File::create(&path).map_err(|e| file_error("create", &path, &e))?;
        let writer = WavWriter::new(BufWriter::new(file), format)
            .map_err(|e| file_error("write", &path, &e))?;
        Ok(Self {
            writer,
            index: shared.add_file(path),
            bytes_per_frame: format.channels() as u64 * 4,
            rate: format.sample_rate(),
        })
    }

    fn write(&mut self, shared: &Shared, samples: &[f32]) -> Result<(), RecordingError> {
        self.writer
            .write(samples)
            .map_err(|e| shared.write_error(self.index, &e))?;
        shared.update(|s| s.bytes += size_of_val(samples) as u64);
        Ok(())
    }

    fn silence(&mut self, shared: &Shared, frames: u64) -> Result<(), RecordingError> {
        let frames = frames.min(MAX_GAP.as_secs() * u64::from(self.rate));
        self.writer
            .write_silence(frames)
            .map_err(|e| shared.write_error(self.index, &e))?;
        shared.update(|s| {
            s.gaps += 1;
            s.bytes += frames * self.bytes_per_frame;
        });
        Ok(())
    }

    fn finish(self, shared: &Shared) -> Result<(), RecordingError> {
        let error = |e| shared.write_error(self.index, &e);
        let mut inner = self.writer.finish().map_err(error)?;
        inner
            .flush()
            .and_then(|()| inner.get_mut().sync_all())
            .map_err(error)
    }
}

fn file_error(verb: &str, path: &Path, error: &std::io::Error) -> RecordingError {
    if error.kind() == std::io::ErrorKind::StorageFull {
        RecordingError::DiskFull {
            path: path.to_owned(),
        }
    } else {
        RecordingError::Failed(io_error(format!("{verb} {}", path.display()), error))
    }
}

pub(crate) type SelectionSource = Arc<dyn Fn() -> Selection + Send + Sync>;

pub(crate) struct MixChunk {
    pub(crate) frame: i64,
    pub(crate) format: StreamFormat,
    pub(crate) samples: Vec<f32>,
}

pub(crate) struct Recorder {
    pub(crate) endpoint: EndpointId,
    started: Instant,
    stop: Arc<AtomicBool>,
    shared: Shared,
    raw: Option<JoinHandle<()>>,
    mix: Option<JoinHandle<()>>,
}

impl Recorder {
    pub(crate) fn start(
        dir: &Path,
        endpoint: EndpointId,
        mix: Option<Receiver<MixChunk>>,
        raw: Option<SelectionSource>,
    ) -> Result<Self, RecordingError> {
        let [year, month, day, hour, minute, second] = wavesprig_win::local_time();
        let folder = unique_dir(
            dir,
            &format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"),
        )?;
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Shared::default();
        let spawn = |name: &str, body: Box<dyn FnOnce() + Send>| {
            thread::Builder::new()
                .name(name.into())
                .spawn(body)
                .map_err(|e| RecordingError::Failed(io_error("spawn recording thread", &e)))
        };
        let mix = match mix {
            Some(rx) => {
                let (path, shared) = (folder.join("mix.wav"), shared.clone());
                Some(spawn(
                    "wavesprig-record-mix",
                    Box::new(move || write_mix(&rx, &path, &shared)),
                )?)
            }
            None => None,
        };
        let raw = match raw {
            Some(selection) => {
                let (stop, shared) = (stop.clone(), shared.clone());
                Some(spawn(
                    "wavesprig-record-raw",
                    Box::new(move || write_raw(endpoint, &folder, &*selection, &stop, &shared)),
                )?)
            }
            None => None,
        };
        Ok(Self {
            endpoint,
            started: Instant::now(),
            stop,
            shared,
            raw,
            mix,
        })
    }

    pub(crate) fn progress(&self) -> (RecordingProgress, bool) {
        self.shared
            .update(|s| (s.progress(self.started), s.error.is_some()))
    }

    /// 混音来源须先断开，写入线程才会结束。
    pub(crate) fn finish(mut self) -> RecordingState {
        self.join();
        self.shared.update(|s| RecordingState::Stopped {
            files: std::mem::take(&mut s.files),
            progress: s.progress(self.started),
            error: s.error.take(),
        })
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Release);
        for handle in [self.raw.take(), self.mix.take()].into_iter().flatten() {
            if handle.join().is_err() {
                self.shared.fail(RecordingError::Failed(PortError::other(
                    "recording thread panicked",
                )));
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.join();
    }
}

fn unique_dir(parent: &Path, name: &str) -> Result<PathBuf, RecordingError> {
    std::fs::create_dir_all(parent).map_err(|e| file_error("create", parent, &e))?;
    for n in 1.. {
        let dir = if n == 1 {
            parent.join(name)
        } else {
            parent.join(format!("{name}-{n}"))
        };
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(file_error("create", &dir, &e)),
        }
    }
    unreachable!()
}

fn write_mix(rx: &Receiver<MixChunk>, path: &Path, shared: &Shared) {
    let mut track: Option<(Track, StreamFormat, i64)> = None;
    let mut part = 1;
    let result = (|| {
        for chunk in rx {
            let frames = (chunk.samples.len() / chunk.format.channels()) as i64;
            if let Some((current, format, next)) = &mut track
                && *format == chunk.format
            {
                if chunk.frame > *next {
                    current.silence(shared, chunk.frame.abs_diff(*next))?;
                }
                current.write(shared, &chunk.samples)?;
                *next = chunk.frame + frames;
                continue;
            }
            if let Some((done, ..)) = track.take() {
                done.finish(shared)?;
                part += 1;
            }
            let name = if part == 1 {
                path.to_owned()
            } else {
                path.with_file_name(format!("mix-{part}.wav"))
            };
            let mut new = Track::create(shared, name, chunk.format)?;
            new.write(shared, &chunk.samples)?;
            track = Some((new, chunk.format, chunk.frame + frames));
        }
        Ok(())
    })();
    let finished = track.map_or(Ok(()), |(t, ..)| t.finish(shared));
    if let Err(e) = result.and(finished) {
        shared.fail(e);
    }
}

fn write_raw(
    endpoint: EndpointId,
    folder: &Path,
    selection: &(dyn Fn() -> Selection + Send + Sync),
    stop: &AtomicBool,
    shared: &Shared,
) {
    let mut current = selection();
    let mut capture = RawCapture::new(
        endpoint_hub(Some(endpoint)),
        qpc_frequency(),
        current.clone(),
    );
    let mut tracks = HashMap::new();
    let mut count = 0;
    let mut failure = None;
    while !stop.load(Ordering::Acquire) && failure.is_none() {
        let wanted = selection();
        if wanted != current {
            capture.set_selection(wanted.clone());
            current = wanted;
        }
        capture.poll(qpc_now(), |event| {
            if failure.is_some() {
                return;
            }
            let result = match event {
                RawEvent::Started { key, format } => {
                    count += 1;
                    let path = folder.join(format!("stream-{count:02}-slot{:02}.wav", key.slot));
                    Track::create(shared, path, format).map(|track| {
                        tracks.insert(key, track);
                    })
                }
                RawEvent::Block { key, samples, .. } => tracks
                    .get_mut(&key)
                    .map_or(Ok(()), |t| t.write(shared, samples)),
                RawEvent::Gap { key, frames, .. } => tracks
                    .get_mut(&key)
                    .map_or(Ok(()), |t| t.silence(shared, frames)),
                RawEvent::Ended { key } => tracks.remove(&key).map_or(Ok(()), |t| t.finish(shared)),
            };
            if let Err(e) = result {
                failure = Some(e);
            }
        });
        thread::sleep(RAW_POLL);
    }
    for (_, track) in tracks {
        if let Err(e) = track.finish(shared) {
            failure.get_or_insert(e);
        }
    }
    if let Some(e) = failure {
        shared.fail(e);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::mpsc;

    use wavesprig_core::ChannelMask;
    use wavesprig_shm::{is_process_alive, open_writer};
    use wavesprig_transport::{BlockInfo, Samples, StreamWriter};

    use super::*;
    use crate::testing::read_wav;

    fn finish(recorder: Recorder) -> (Vec<PathBuf>, RecordingProgress) {
        let RecordingState::Stopped {
            files,
            progress,
            error,
        } = recorder.finish()
        else {
            unreachable!()
        };
        assert_eq!(error, None);
        (files, progress)
    }

    #[test]
    fn mix_fills_gaps_splits_on_format_change_and_finalizes() {
        let temp = tempfile::tempdir().unwrap();
        let stereo = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let mono = StreamFormat::new(48_000, 1, ChannelMask::MONO).unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let recorder =
            Recorder::start(temp.path(), EndpointId::from_u128(1), Some(rx), None).unwrap();
        let chunk = |frame, format, samples: &[f32]| MixChunk {
            frame,
            format,
            samples: samples.to_vec(),
        };
        tx.send(chunk(100, stereo, &[0.5, -0.5, 0.25, -0.25]))
            .unwrap();
        // 帧 102..104 丢失。
        tx.send(chunk(104, stereo, &[1.0, 1.0])).unwrap();
        tx.send(chunk(105, mono, &[0.75])).unwrap();
        drop(tx);
        let (files, progress) = finish(recorder);
        assert_eq!(progress.gaps, 1);
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("mix.wav"));
        assert!(files[1].ends_with("mix-2.wav"));
        let (channels, rate, samples) = read_wav(&files[0]);
        assert_eq!((channels, rate), (2, 48_000));
        assert_eq!(
            samples,
            [0.5, -0.5, 0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0]
        );
        assert_eq!(read_wav(&files[1]).2, [0.75]);
        assert_eq!(
            progress.bytes,
            std::fs::metadata(&files[0]).unwrap().len()
                + std::fs::metadata(&files[1]).unwrap().len()
        );
    }

    fn push(stream: &mut StreamWriter, value: f32) {
        let samples = [value; 2 * 480];
        let block = BlockInfo {
            frames: 480,
            qpc: qpc_now(),
            engine_time: None,
            discontinuity: false,
        };
        // SAFETY: `samples` 含 480 帧 2 声道，调用期间不被写入。
        unsafe { stream.push(Samples::Interleaved(samples.as_ptr()), block) }.unwrap();
    }

    #[test]
    fn raw_recording_ignores_residue_present_at_start() {
        let temp = tempfile::tempdir().unwrap();
        let endpoint = test_endpoint(0);
        let (_hub, writer) = open_writer(endpoint, [""; 0]).unwrap();
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let open = || {
            writer
                .open_stream(format, qpc_now(), is_process_alive)
                .unwrap()
        };
        let mut ended = open();
        let mut live = open();
        for _ in 0..10 {
            push(&mut ended, 0.25);
            push(&mut live, 0.25);
        }
        drop(ended);

        let recorder = Recorder::start(
            temp.path(),
            endpoint,
            None,
            Some(Arc::new(|| Selection::All)),
        )
        .unwrap();
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(10));
            push(&mut live, 0.5);
        }
        let (files, _) = finish(recorder);
        assert_eq!(files.len(), 1, "{files:?}");
        let samples = read_wav(&files[0]).2;
        assert!(!samples.is_empty() && samples.iter().all(|&x| matches!(x, 0.5)));
    }

    /// 本进程 `Local\` 命名空间中的测试端点；`tag` 区分同时运行的测试。
    fn test_endpoint(tag: u128) -> EndpointId {
        EndpointId::from_u128(
            0x7e57_0000_0000_0000_0000_0000_0000_0000 | tag << 64 | u128::from(std::process::id()),
        )
    }

    #[test]
    fn raw_recording_follows_the_selection() {
        let temp = tempfile::tempdir().unwrap();
        let endpoint = test_endpoint(1);
        let (_hub, writer) = open_writer(endpoint, [""; 0]).unwrap();
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let open = || {
            writer
                .open_stream(format, qpc_now(), is_process_alive)
                .unwrap()
        };
        let (mut a, mut b) = (open(), open());
        let only_a = Selection::Streams([a.key()].into());
        let chosen = Arc::new(Mutex::new(only_a.clone()));
        let source: SelectionSource = {
            let chosen = Arc::clone(&chosen);
            Arc::new(move || chosen.lock().unwrap().clone())
        };
        let recorder = Recorder::start(temp.path(), endpoint, None, Some(source)).unwrap();
        let mut run = |a_value, b_value| {
            for _ in 0..15 {
                thread::sleep(Duration::from_millis(10));
                push(&mut a, a_value);
                push(&mut b, b_value);
            }
        };
        run(0.25, 0.5);
        *chosen.lock().unwrap() = Selection::Streams(BTreeSet::new());
        run(0.75, 0.5);
        *chosen.lock().unwrap() = only_a;
        run(1.0, 0.5);
        let (files, _) = finish(recorder);
        assert_eq!(files.len(), 2, "{files:?}");
        let first = read_wav(&files[0]).2;
        let second = read_wav(&files[1]).2;
        // 移出与选入时正在读的块可能各多录或少录一块，但不会录到另一条流或移出期间的数据。
        assert!(first.contains(&0.25) && first.iter().all(|&x| matches!(x, 0.25 | 0.75)));
        assert!(second.contains(&1.0) && second.iter().all(|&x| matches!(x, 1.0 | 0.75)));
        let extra = first
            .iter()
            .chain(&second)
            .filter(|&&x| matches!(x, 0.75))
            .count();
        assert!(extra <= 2 * 2 * 480, "{extra}");
    }

    #[test]
    fn disk_full_keeps_the_affected_path() {
        let path = Path::new("mix.wav");
        let error = std::io::Error::from_raw_os_error(112);
        assert_eq!(
            file_error("write", path, &error),
            RecordingError::DiskFull { path: path.into() }
        );
    }

    #[test]
    fn unwritable_folder_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let blocker = temp.path().join("file");
        std::fs::write(&blocker, b"x").unwrap();
        let error = Recorder::start(
            &blocker,
            EndpointId::from_u128(1),
            None,
            Some(Arc::new(|| Selection::All)),
        )
        .err()
        .unwrap();
        assert!(
            matches!(&error, RecordingError::Failed(e) if e.message.starts_with("create")),
            "{error:?}"
        );
    }
}
