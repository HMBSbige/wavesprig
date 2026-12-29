//! 混音与逐流原始 WAV 使用同一采集范围。缺口补静音，移出范围的流收尾，再次选入时另起文件。

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_capture::{RawCapture, RawEvent, Selection, WAV_HEADER_LEN, WavWriter};
use wavesprig_core::{EndpointId, StreamFormat};
use wavesprig_deploy::ports::PortError;
use wavesprig_session::{AudioBlock, SinkError, endpoint_hub};
use wavesprig_shm::{qpc_frequency, qpc_now};
use wavesprig_win::io_error;

use crate::model::{Recording, RecordingError, RecordingProgress, RecordingState};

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

/// 每块 10 ms，最多积压 4 秒。
const MIX_BACKLOG: usize = 400;

struct MixChunk {
    frame: i64,
    format: StreamFormat,
    samples: Vec<f32>,
}

struct MixInput {
    tx: SyncSender<MixChunk>,
    tail: Option<MixChunk>,
}

#[derive(Clone, Default)]
pub(crate) struct MixTap(Arc<Mutex<Option<MixInput>>>);

impl MixTap {
    fn input(&self) -> std::sync::MutexGuard<'_, Option<MixInput>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn block(&self, block: &AudioBlock<'_>) -> Result<(), SinkError> {
        if let Some(input) = &mut *self.input() {
            input.push(MixChunk {
                frame: block.frame,
                format: StreamFormat::new(
                    block.sample_rate,
                    block.channels(),
                    block.layout.mask(),
                )?,
                samples: block.interleaved(),
            });
        }
        Ok(())
    }

    fn close(self) {
        // 先断开采集，再等待队列腾出位置；不能在持锁期间阻塞音频线程。
        let input = self.input().take();
        if let Some(MixInput {
            tx,
            tail: Some(chunk),
        }) = input
        {
            let _ = tx.send(chunk);
        }
    }
}

impl MixInput {
    fn push(&mut self, chunk: MixChunk) {
        // 通过后续块的帧号识别缺口，队列满时也保留末块，避免停止时丢失尾部时间线。
        self.tail = match self.tx.try_send(chunk) {
            Err(TrySendError::Full(chunk)) => Some(chunk),
            _ => None,
        };
    }
}

pub(crate) struct Recorder {
    endpoint: EndpointId,
    started: Instant,
    stop: Arc<AtomicBool>,
    shared: Shared,
    raw: Option<JoinHandle<()>>,
    mix: Option<(MixTap, JoinHandle<()>)>,
}

impl Recorder {
    pub(crate) fn start(
        dir: &Path,
        endpoint: EndpointId,
        mix: Option<MixTap>,
        raw: Option<SelectionSource>,
    ) -> Result<Self, RecordingError> {
        let folder = crate::create_output_dir(dir).map_err(|e| file_error("create", dir, &e))?;
        let mut recorder = Self {
            endpoint,
            started: Instant::now(),
            stop: Arc::new(AtomicBool::new(false)),
            shared: Shared::default(),
            raw: None,
            mix: None,
        };
        if let Some(tap) = mix {
            let path = folder.join("mix.wav");
            let shared = recorder.shared.clone();
            let (tx, rx) = mpsc::sync_channel(MIX_BACKLOG);
            let writer = spawn("wavesprig-record-mix", move || {
                write_mix(&rx, &path, &shared);
            })?;
            *tap.input() = Some(MixInput { tx, tail: None });
            recorder.mix = Some((tap, writer));
        }
        if let Some(selection) = raw {
            let stop = recorder.stop.clone();
            let shared = recorder.shared.clone();
            recorder.raw = Some(spawn("wavesprig-record-raw", move || {
                write_raw(endpoint, &folder, &*selection, &stop, &shared, || {
                    thread::sleep(RAW_POLL);
                });
            })?);
        }
        Ok(recorder)
    }

    pub(crate) fn progress(&self) -> (RecordingProgress, bool) {
        let exited = self.raw.as_ref().is_some_and(JoinHandle::is_finished)
            || self
                .mix
                .as_ref()
                .is_some_and(|(_, writer)| writer.is_finished());
        self.shared
            .update(|s| (s.progress(self.started), s.error.is_some() || exited))
    }

    pub(crate) fn finish(mut self, failure: Option<RecordingError>) -> Recording {
        self.join();
        Recording {
            endpoint: self.endpoint,
            state: self.shared.update(|s| RecordingState::Stopped {
                files: std::mem::take(&mut s.files),
                progress: s.progress(self.started),
                error: s.error.take().or(failure),
            }),
        }
    }

    fn join(&mut self) {
        self.stop.store(true, Ordering::Release);
        let mix = self.mix.take().map(|(tap, writer)| {
            tap.close();
            writer
        });
        for handle in [self.raw.take(), mix].into_iter().flatten() {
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

fn spawn(
    name: &str,
    body: impl FnOnce() + Send + 'static,
) -> Result<JoinHandle<()>, RecordingError> {
    thread::Builder::new()
        .name(name.into())
        .spawn(body)
        .map_err(|e| RecordingError::Failed(io_error("spawn recording thread", &e)))
}

fn write_mix(rx: &Receiver<MixChunk>, path: &Path, shared: &Shared) {
    let mut track: Option<(Track, StreamFormat, i64)> = None;
    let mut part = 1;
    let result = (|| {
        for chunk in rx {
            let frames = (chunk.samples.len() / chunk.format.channels()) as i64;
            if let Some((current, format, next)) = &mut track {
                if chunk.frame > *next {
                    current.silence(shared, chunk.frame.abs_diff(*next))?;
                }
                if *format == chunk.format {
                    current.write(shared, &chunk.samples)?;
                    *next = chunk.frame + frames;
                    continue;
                }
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
    selection: &dyn Fn() -> Selection,
    stop: &AtomicBool,
    shared: &Shared,
    mut wait: impl FnMut(),
) {
    let mut capture = RawCapture::new(endpoint_hub(Some(endpoint)), qpc_frequency(), selection());
    let mut tracks = HashMap::new();
    let mut count = 0;
    let mut failure = None;
    loop {
        // 停止时仍排空一次有界轮询，保留休眠期间已发布的尾块。
        let stopping = stop.load(Ordering::Acquire);
        capture.set_selection(selection());
        capture.poll(qpc_now(), |event| {
            if failure.is_some() {
                return;
            }
            failure = match event {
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
            }
            .err();
        });
        if stopping || failure.is_some() {
            break;
        }
        wait();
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

    use wavesprig_core::ChannelMask;
    use wavesprig_shm::{is_process_alive, open_writer};
    use wavesprig_transport::{BLOCKS_PER_STREAM, BlockInfo, Samples, StreamWriter};

    use super::*;
    use crate::testing::read_wav;

    fn finish(recorder: Recorder) -> (Vec<PathBuf>, RecordingProgress) {
        let RecordingState::Stopped {
            files,
            progress,
            error,
        } = recorder.finish(None).state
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
        let tap = MixTap::default();
        let recorder =
            Recorder::start(temp.path(), test_endpoint(6), Some(tap.clone()), None).unwrap();
        let chunk = |frame, format, samples: &[f32]| MixChunk {
            frame,
            format,
            samples: samples.to_vec(),
        };
        {
            let mut input = tap.input();
            let input = input.as_mut().unwrap();
            input.push(chunk(100, stereo, &[0.5, -0.5, 0.25, -0.25]));
            input.push(chunk(104, stereo, &[1.0, 1.0]));
            input.push(chunk(106, mono, &[0.75]));
        }
        let (files, progress) = finish(recorder);
        assert_eq!(progress.gaps, 2);
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("mix.wav"));
        assert!(files[1].ends_with("mix-2.wav"));
        let (channels, rate, samples) = read_wav(&files[0]);
        assert_eq!((channels, rate), (2, 48_000));
        assert_eq!(
            samples,
            [
                0.5, -0.5, 0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0
            ]
        );
        assert_eq!(read_wav(&files[1]).2, [0.75]);
        assert_eq!(
            progress.bytes,
            std::fs::metadata(&files[0]).unwrap().len()
                + std::fs::metadata(&files[1]).unwrap().len()
        );
    }

    #[test]
    fn stopping_with_a_full_mix_queue_preserves_the_end_and_accounts_for_the_gap() {
        let temp = tempfile::tempdir().unwrap();
        let format = StreamFormat::new(48_000, 1, ChannelMask::MONO).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut input = MixInput { tx, tail: None };
        for frame in 0..3 {
            input.push(MixChunk {
                frame,
                format,
                samples: vec![0.5],
            });
        }
        let tap = MixTap::default();
        *tap.input() = Some(input);
        let path = temp.path().join("mix.wav");
        let shared = Shared::default();
        thread::scope(|s| {
            s.spawn(move || tap.close());
            write_mix(&rx, &path, &shared);
        });
        assert_eq!(shared.update(|s| s.gaps), 1);
        assert_eq!(read_wav(&path).2, [0.5, 0.0, 0.5]);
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
    fn raw_stop_drains_the_tail_published_while_waiting() {
        let temp = tempfile::tempdir().unwrap();
        let endpoint = test_endpoint(2);
        let (_hub, writer) = open_writer(endpoint, None).unwrap();
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let mut stream = writer
            .open_stream(format, qpc_now(), is_process_alive)
            .unwrap();
        let stop = AtomicBool::new(false);
        let shared = Shared::default();
        let mut waits = 0;
        write_raw(
            endpoint,
            temp.path(),
            &|| Selection::All,
            &stop,
            &shared,
            || {
                waits += 1;
                assert_eq!(waits, 1);
                push(&mut stream, 0.5);
                stop.store(true, Ordering::Release);
            },
        );
        assert_eq!(waits, 1);
        shared.update(|s| {
            assert_eq!(s.error, None);
            assert_eq!(s.files.len(), 1);
            assert_eq!(read_wav(&s.files[0]).2, [0.5; 2 * 480]);
            assert_eq!(s.bytes, WAV_HEADER_LEN + 2 * 480 * 4);
        });
    }

    #[test]
    fn raw_write_failure_does_not_wait_or_retry() {
        let temp = tempfile::tempdir().unwrap();
        let endpoint = test_endpoint(3);
        let (_hub, writer) = open_writer(endpoint, None).unwrap();
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let _stream = writer
            .open_stream(format, qpc_now(), is_process_alive)
            .unwrap();
        let shared = Shared::default();
        write_raw(
            endpoint,
            &temp.path().join("missing"),
            &|| Selection::All,
            &AtomicBool::new(false),
            &shared,
            || panic!("failed recorder must not wait or retry"),
        );
        shared.update(|s| {
            assert!(s.error.is_some());
            assert!(s.files.is_empty());
        });
    }

    #[test]
    fn raw_poll_is_bounded_even_when_every_read_publishes_another_block() {
        let endpoint = test_endpoint(4);
        let (_hub, writer) = open_writer(endpoint, None).unwrap();
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let mut stream = writer
            .open_stream(format, qpc_now(), is_process_alive)
            .unwrap();
        let mut capture = RawCapture::new(
            endpoint_hub(Some(endpoint)),
            qpc_frequency(),
            Selection::All,
        );
        capture.poll(qpc_now(), |_| {});
        push(&mut stream, 0.5);
        let mut blocks = 0;
        capture.poll(qpc_now(), |event| {
            if let RawEvent::Block { .. } = event {
                blocks += 1;
                assert!(blocks <= BLOCKS_PER_STREAM);
                push(&mut stream, 0.5);
            }
        });
        assert_eq!(blocks, BLOCKS_PER_STREAM);
        let mut tail = 0;
        capture.poll(qpc_now(), |event| {
            if let RawEvent::Block { .. } = event {
                tail += 1;
            }
        });
        assert_eq!(tail, 1);
    }

    #[test]
    fn progress_detects_panicked_threads_and_finish_preserves_the_first_error() {
        for raw in [false, true] {
            for prior in [None, Some(RecordingError::NoMonitor)] {
                let handle =
                    spawn("wavesprig-record-test", || panic!("recording failure")).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !handle.is_finished() {
                    assert!(Instant::now() < deadline, "recording thread did not exit");
                    thread::yield_now();
                }
                let mut recorder = Recorder {
                    endpoint: test_endpoint(5),
                    started: Instant::now(),
                    stop: Arc::new(AtomicBool::new(false)),
                    shared: Shared::default(),
                    raw: None,
                    mix: None,
                };
                if raw {
                    recorder.raw = Some(handle);
                } else {
                    recorder.mix = Some((MixTap::default(), handle));
                }
                assert!(recorder.progress().1);
                if let Some(error) = &prior {
                    recorder.shared.fail(error.clone());
                }
                let RecordingState::Stopped { error, .. } = recorder.finish(None).state else {
                    unreachable!()
                };
                assert_eq!(
                    error,
                    Some(
                        prior.unwrap_or_else(|| RecordingError::Failed(PortError::other(
                            "recording thread panicked",
                        )))
                    )
                );
            }
        }
    }

    #[test]
    fn raw_recording_ignores_residue_present_at_start() {
        let temp = tempfile::tempdir().unwrap();
        let endpoint = test_endpoint(0);
        let (_hub, writer) = open_writer(endpoint, None).unwrap();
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
        let (_hub, writer) = open_writer(endpoint, None).unwrap();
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
