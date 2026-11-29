//! Микрофон и колонки — напрямую из ядра, мимо окна.
//!
//! Раньше звук снимал и играл вебвью: каждые 20 мс кусок отсчётов шёл из окна
//! в ядро и обратно, сотня сообщений в секунду. На слабом ноутбуке (29.11.2026,
//! HP 2014 года, процессор на 99%) окно первым лишалось времени, и вместе с ним
//! вставал звук: «собеседник замолчал», обрыв. Теперь звук живёт в своих
//! потоках: системные колбэки `cpal` и поток обработки, которым окно не мешает.
//!
//! Эхоподавление, шумодав и автоусиление, которые раньше давал браузер, —
//! здесь же: `sonora`, перенос на Rust модуля обработки звука из WebRTC, того
//! самого, что стоит в браузерах. Образцом эха служит то, что мы отдаём в
//! колонки: сведение копирует каждый свой кадр сюда.
//!
//! Схема:
//!
//! ```text
//! микрофон ─колбэк─▶ кольцо ─▶ поток обработки (AEC/NS/AGC) ─▶ кодировщик
//!                                   ▲
//! сведение (bred-voice) ─образец эха┘
//!        └──────────────▶ кольцо ─колбэк─▶ колонки
//! ```

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use ringbuf::{
    traits::{Consumer, Observer, Producer, Split},
    HeapRb,
};
use serde::Serialize;
use sonora::{
    config::{EchoCanceller, GainController2, HighPassFilter, NoiseSuppression},
    AudioProcessing, Config, StreamConfig,
};

use super::{codec::FRAME, AudioEngine};
use crate::net::media::Track;

/// Частота ядра: на ней кодирует Opus и работает обработка.
pub const RATE: u32 = 48_000;
/// Кадр обработки — 10 мс, как требует модуль WebRTC.
const TEN_MS: usize = (RATE / 100) as usize;
/// Не копить в колонках больше этого: дальше — уже задержка, а не запас.
const OUTPUT_MAX: Duration = Duration::from_millis(160);
/// Сколько тишины подложить колонкам при старте, чтобы первые кадры не рвались.
const OUTPUT_PREFILL: Duration = Duration::from_millis(40);
/// Как часто поток обработки забирает накопленное.
const WORKER_STEP: Duration = Duration::from_millis(5);
/// Как часто отдавать уровень микрофона интерфейсу: чаще глаз не заметит.
const LEVEL_EVERY: Duration = Duration::from_millis(60);
/// Примерная задержка от колонок до микрофона — подсказка эхоподавлению,
/// дальше оно уточняет её само.
const ECHO_DELAY_MS: i32 = 60;

/// Что подключено: имена для настроек.
#[derive(Debug, Clone, Serialize, Default)]
pub struct DeviceList {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

/// Список микрофонов и колонок.
pub fn list() -> DeviceList {
    let host = cpal::default_host();
    let names = |devices: Option<Vec<cpal::Device>>| -> Vec<String> {
        let mut out: Vec<String> = devices
            .unwrap_or_default()
            .iter()
            .filter_map(device_name)
            .collect();
        out.dedup();
        out
    };
    DeviceList {
        inputs: names(host.input_devices().ok().map(Iterator::collect)),
        outputs: names(host.output_devices().ok().map(Iterator::collect)),
        default_input: host.default_input_device().as_ref().and_then(device_name),
        default_output: host.default_output_device().as_ref().and_then(device_name),
    }
}

/// Имя для сравнения: без регистра, без «по умолчанию —» и без хвоста в
/// скобках. Вебвью и система называют одно устройство чуть по-разному:
/// «RØDE PodMic USB (19f7:0029)» и «RØDE PodMic USB».
pub fn normalize(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let without_prefix = ["по умолчанию -", "default -", "связь -", "communications -"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
        .unwrap_or(&lower)
        .trim()
        .to_string();
    // Срезаем только номер USB вида «(19f7:0029)»: на Windows почти все
    // микрофоны зовутся «Микрофон (устройство)», и скобки там — само имя.
    let base = match without_prefix.rfind(" (") {
        Some(at) if is_usb_id(&without_prefix[at + 2..]) => without_prefix[..at].to_string(),
        _ => without_prefix,
    };
    base.trim().to_string()
}

fn is_usb_id(tail: &str) -> bool {
    let Some(inner) = tail.strip_suffix(')') else {
        return false;
    };
    let mut parts = inner.split(':');
    matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None)
        if a.len() == 4 && b.len() == 4
            && a.chars().chain(b.chars()).all(|c| c.is_ascii_hexdigit()))
}

/// Найти устройство по имени из настроек; нет такого — системное.
fn pick(
    devices: Vec<cpal::Device>,
    wanted: Option<&str>,
    fallback: Option<cpal::Device>,
) -> Option<cpal::Device> {
    let Some(wanted) = wanted.map(normalize).filter(|w| !w.is_empty()) else {
        return fallback;
    };
    let named: Vec<(String, cpal::Device)> = devices
        .into_iter()
        .filter_map(|d| device_name(&d).map(|n| (normalize(&n), d)))
        .collect();
    let exact = named.iter().position(|(n, _)| *n == wanted);
    let loose = || {
        named
            .iter()
            .position(|(n, _)| n.contains(&wanted) || wanted.contains(n.as_str()))
    };
    match exact.or_else(loose) {
        Some(at) => named.into_iter().nth(at).map(|(_, d)| d),
        None => fallback,
    }
}

/// Линейный пересчёт частоты для чередующихся каналов. Для голоса между 44,1
/// и 48 кГц этого достаточно: разница на слух не заметна, а задержки нет.
pub struct Resampler {
    channels: usize,
    /// Сколько входных отсчётов на один выходной.
    step: f64,
    pos: f64,
    last: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            step: f64::from(from) / f64::from(to),
            pos: -1.0,
            last: vec![0.0; channels.max(1)],
        }
    }

    pub fn is_identity(&self) -> bool {
        (self.step - 1.0).abs() < f64::EPSILON
    }

    /// Пересчитать кусок; хвост помнится до следующего вызова.
    ///
    /// `pos` — место следующего выходного отсчёта во входном куске; индекс
    /// -1 — последний отсчёт прошлого куска, поэтому шов между кусками гладкий.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        let frames = input.len() / ch;
        if frames == 0 {
            return;
        }
        let last = &self.last;
        let sample = |i: isize, c: usize| -> f32 {
            if i < 0 {
                last[c]
            } else {
                input[i as usize * ch + c]
            }
        };
        let end = (frames - 1) as f64;
        while self.pos < end {
            let base = self.pos.floor();
            let frac = (self.pos - base) as f32;
            let i = base as isize;
            for c in 0..ch {
                let a = sample(i, c);
                let b = sample(i + 1, c);
                out.push(a + (b - a) * frac);
            }
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        for c in 0..ch {
            self.last[c] = input[(frames - 1) * ch + c];
        }
    }
}

/// Что общее у потоков звука и тех, кто ими управляет.
struct Live {
    stop: AtomicBool,
    muted: AtomicBool,
    /// «Послушать себя»: свой обработанный голос — в свои же колонки.
    monitor: AtomicBool,
    /// Свой голос для «послушать себя», 48 кГц моно.
    monitor_buf: Mutex<VecDeque<f32>>,
    /// Частота колонок — для пересчёта перед кольцом.
    output_rate: AtomicU32,
}

/// Идущий звук: остановка сама закрывает потоки.
struct Running {
    live: Arc<Live>,
    io: Option<thread::JoinHandle<()>>,
    worker: Option<thread::JoinHandle<()>>,
    engine: AudioEngine,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.live.stop.store(true, Ordering::Release);
        self.engine.set_native(None);
        if let Some(io) = self.io.take() {
            io.thread().unpark();
            let _ = io.join();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Звук ядра: один на приложение.
#[derive(Default)]
pub struct NativeAudio {
    running: Mutex<Option<Running>>,
}

impl NativeAudio {
    /// Открыть микрофон и колонки. Имена — из настроек; пусто — системные.
    pub fn start(
        &self,
        engine: &AudioEngine,
        on_level: Arc<dyn Fn(f32) + Send + Sync>,
        mic: Option<String>,
        speaker: Option<String>,
    ) -> Result<()> {
        self.stop();
        let live = Arc::new(Live {
            stop: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            monitor: AtomicBool::new(false),
            monitor_buf: Mutex::new(VecDeque::new()),
            output_rate: AtomicU32::new(RATE),
        });

        // Кольца: микрофон → обработка и сведение → колонки. Ёмкость — секунда.
        let (mic_tx, mic_rx) = HeapRb::<f32>::new(RATE as usize).split();
        let (out_tx, out_rx) = HeapRb::<f32>::new(RATE as usize * 2).split();
        let (render_tx, render_rx) = mpsc::channel::<Vec<f32>>();

        // Потоки cpal живут в своём потоке: на части систем их нельзя
        // передавать между потоками, а держать надо до самой остановки.
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32>>();
        let io_live = live.clone();
        let io = thread::Builder::new()
            .name("bred-audio-io".into())
            .spawn(move || match open_streams(mic, speaker, mic_tx, out_rx) {
                Ok((input, output, mic_rate, out_rate)) => {
                    io_live.output_rate.store(out_rate, Ordering::Release);
                    let _ = ready_tx.send(Ok(mic_rate));
                    while !io_live.stop.load(Ordering::Acquire) {
                        thread::park_timeout(Duration::from_millis(200));
                    }
                    drop(input);
                    drop(output);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .context("поток звука не поднялся")?;
        let mic_rate = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow!("звук не открылся за 5 секунд"))??;

        // Сведение кладёт каждый свой кадр в колонки и копию — образцом эха.
        let out_tx = Arc::new(Mutex::new(out_tx));
        let hook_live = live.clone();
        let mut out_resampler: Option<Resampler> = None;
        let prefilled = AtomicBool::new(false);
        engine.set_native(Some(Arc::new(Mutex::new(move |mix: &[f32]| {
            let rate = hook_live.output_rate.load(Ordering::Acquire);
            let mut frame = mix.to_vec();
            mix_monitor(&hook_live, &mut frame);
            let _ = render_tx.send(downmix(mix));
            let resampler = out_resampler.get_or_insert_with(|| Resampler::new(RATE, rate, 2));
            let mut out = Vec::with_capacity(frame.len() + 8);
            resampler.process(&frame, &mut out);
            let mut ring = out_tx.lock();
            if !prefilled.swap(true, Ordering::AcqRel) {
                let pad = (rate as usize * 2) * OUTPUT_PREFILL.as_millis() as usize / 1000;
                for _ in 0..pad {
                    let _ = ring.try_push(0.0);
                }
            }
            let max = (rate as usize * 2) * OUTPUT_MAX.as_millis() as usize / 1000;
            // Колонки не успевают — кадр выбрасываем: сыгранный с опозданием,
            // он только растянул бы задержку.
            if ring.occupied_len() + out.len() <= max {
                ring.push_slice(&out);
            }
        }))));

        let worker_live = live.clone();
        let worker_engine = engine.clone();
        let worker = thread::Builder::new()
            .name("bred-audio-dsp".into())
            .spawn(move || {
                run_worker(
                    worker_live,
                    worker_engine,
                    mic_rx,
                    render_rx,
                    mic_rate,
                    on_level,
                )
            })
            .context("поток обработки звука не поднялся")?;

        *self.running.lock() = Some(Running {
            live,
            io: Some(io),
            worker: Some(worker),
            engine: engine.clone(),
        });
        tracing::info!(mic_rate, "звук идёт через ядро");
        Ok(())
    }

    pub fn stop(&self) {
        // Drop закрывает потоки — вне замка, чтобы join не держал его.
        let running = self.running.lock().take();
        drop(running);
    }

    pub fn is_running(&self) -> bool {
        self.running.lock().is_some()
    }

    pub fn set_muted(&self, muted: bool) {
        if let Some(r) = self.running.lock().as_ref() {
            r.live.muted.store(muted, Ordering::Release);
        }
    }

    pub fn set_monitor(&self, on: bool) {
        if let Some(r) = self.running.lock().as_ref() {
            r.live.monitor.store(on, Ordering::Release);
            if !on {
                r.live.monitor_buf.lock().clear();
            }
        }
    }
}

/// Добавить свой голос «послушать себя» к кадру сведения.
fn mix_monitor(live: &Live, frame: &mut [f32]) {
    if !live.monitor.load(Ordering::Acquire) {
        return;
    }
    let mut buf = live.monitor_buf.lock();
    for pair in frame.as_chunks_mut::<2>().0 {
        let Some(s) = buf.pop_front() else { break };
        pair[0] += s;
        pair[1] += s;
    }
}

/// Стерео в моно — образец эха для обработки.
fn downmix(stereo: &[f32]) -> Vec<f32> {
    stereo
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| (p[0] + p[1]) * 0.5)
        .collect()
}

type Streams = (cpal::Stream, cpal::Stream, u32, u32);

fn open_streams(
    mic: Option<String>,
    speaker: Option<String>,
    mut mic_tx: impl Producer<Item = f32> + Send + 'static,
    mut out_rx: impl Consumer<Item = f32> + Send + 'static,
) -> Result<Streams> {
    let host = cpal::default_host();
    let input = pick(
        host.input_devices()
            .map(Iterator::collect)
            .unwrap_or_default(),
        mic.as_deref(),
        host.default_input_device(),
    )
    .ok_or_else(|| anyhow!("микрофон не найден"))?;
    let output = pick(
        host.output_devices()
            .map(Iterator::collect)
            .unwrap_or_default(),
        speaker.as_deref(),
        host.default_output_device(),
    )
    .ok_or_else(|| anyhow!("колонки не найдены"))?;

    let in_cfg = preferred(
        input.default_input_config(),
        input.supported_input_configs().ok(),
    )
    .context("микрофон не отдаёт настройки")?;
    let out_cfg = preferred(
        output.default_output_config(),
        output.supported_output_configs().ok(),
    )
    .context("колонки не отдают настройки")?;
    let in_rate = in_cfg.sample_rate();
    let out_rate = out_cfg.sample_rate();
    let in_ch = in_cfg.channels() as usize;
    let out_ch = out_cfg.channels() as usize;

    let err =
        |what: &'static str| move |e: cpal::Error| tracing::warn!(%e, "{what}: ошибка потока");

    let mut mono = Vec::with_capacity(4096);
    let mut on_input = move |data: &[f32]| {
        mono.clear();
        mono.extend(
            data.chunks(in_ch.max(1))
                .map(|f| f.iter().sum::<f32>() / f.len() as f32),
        );
        let _ = mic_tx.push_slice(&mono);
    };
    let input_stream = match in_cfg.sample_format() {
        cpal::SampleFormat::F32 => input.build_input_stream::<f32, _, _>(
            in_cfg.config(),
            move |data, _| on_input(data),
            err("микрофон"),
            None,
        ),
        cpal::SampleFormat::I16 => {
            let mut scratch = Vec::with_capacity(4096);
            input.build_input_stream::<i16, _, _>(
                in_cfg.config(),
                move |data, _| {
                    scratch.clear();
                    scratch.extend(data.iter().map(|s| f32::from(*s) / 32768.0));
                    on_input(&scratch);
                },
                err("микрофон"),
                None,
            )
        }
        other => return Err(anyhow!("микрофон отдаёт неподдерживаемый формат {other:?}")),
    }
    .context("микрофон не открылся — проверьте разрешение на доступ к микрофону")?;

    let mut stereo = Vec::with_capacity(8192);
    let mut fill = move |frames: usize, write: &mut dyn FnMut(usize, usize, f32)| {
        stereo.resize(frames * 2, 0.0);
        let got = out_rx.pop_slice(&mut stereo);
        stereo[got..].fill(0.0);
        for f in 0..frames {
            let (l, r) = (stereo[f * 2], stereo[f * 2 + 1]);
            for c in 0..out_ch {
                let v = match (out_ch, c) {
                    (1, _) => (l + r) * 0.5,
                    (_, 0) => l,
                    (_, 1) => r,
                    _ => 0.0,
                };
                write(f, c, v);
            }
        }
    };
    let output_stream = match out_cfg.sample_format() {
        cpal::SampleFormat::F32 => output.build_output_stream::<f32, _, _>(
            out_cfg.config(),
            move |data, _| {
                let frames = data.len() / out_ch.max(1);
                fill(frames, &mut |f, c, v| data[f * out_ch + c] = v);
            },
            err("колонки"),
            None,
        ),
        cpal::SampleFormat::I16 => output.build_output_stream::<i16, _, _>(
            out_cfg.config(),
            move |data, _| {
                let frames = data.len() / out_ch.max(1);
                fill(frames, &mut |f, c, v| {
                    data[f * out_ch + c] = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                });
            },
            err("колонки"),
            None,
        ),
        other => {
            return Err(anyhow!(
                "колонки принимают неподдерживаемый формат {other:?}"
            ))
        }
    }
    .context("колонки не открылись")?;

    input_stream.play().context("микрофон не запустился")?;
    output_stream.play().context("колонки не запустились")?;
    tracing::info!(
        mic = device_name(&input).unwrap_or_default(),
        speaker = device_name(&output).unwrap_or_default(),
        in_rate,
        out_rate,
        in_ch,
        out_ch,
        "микрофон и колонки открыты ядром"
    );
    Ok((input_stream, output_stream, in_rate, out_rate))
}

/// Настройки устройства: 48 кГц, если умеет, — тогда без пересчёта; иначе его
/// собственные. Формат — f32 или i16.
fn preferred<I>(
    default: Result<cpal::SupportedStreamConfig, cpal::Error>,
    supported: Option<I>,
) -> Result<cpal::SupportedStreamConfig>
where
    I: Iterator<Item = cpal::SupportedStreamConfigRange>,
{
    let default = default.map_err(|e| anyhow!("{e}"))?;
    let usable =
        |f: cpal::SampleFormat| matches!(f, cpal::SampleFormat::F32 | cpal::SampleFormat::I16);
    if default.sample_rate() == RATE && usable(default.sample_format()) {
        return Ok(default);
    }
    if let Some(ranges) = supported {
        let ranges: Vec<_> = ranges.collect();
        let at_48k = |f: cpal::SampleFormat| {
            ranges.iter().find(|r| {
                r.sample_format() == f
                    && r.min_sample_rate() <= RATE
                    && r.max_sample_rate() >= RATE
                    && r.channels() == default.channels()
            })
        };
        if let Some(range) =
            at_48k(cpal::SampleFormat::F32).or_else(|| at_48k(cpal::SampleFormat::I16))
        {
            return Ok((*range).with_sample_rate(RATE));
        }
    }
    if usable(default.sample_format()) {
        Ok(default)
    } else {
        Err(anyhow!("устройство не умеет ни f32, ни i16"))
    }
}

fn processing() -> AudioProcessing {
    let config = Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: Some(EchoCanceller::default()),
        noise_suppression: Some(NoiseSuppression::default()),
        gain_controller2: Some(GainController2::default()),
        ..Default::default()
    };
    let stream = StreamConfig::new(RATE, 1);
    let mut apm = AudioProcessing::builder()
        .config(config)
        .capture_config(stream)
        .render_config(stream)
        .build();
    let _ = apm.set_stream_delay_ms(ECHO_DELAY_MS);
    apm
}

/// Поток обработки: эхо, шум, громкость — и в кодировщик по 20 мс.
fn run_worker(
    live: Arc<Live>,
    engine: AudioEngine,
    mut mic_rx: impl Consumer<Item = f32>,
    render_rx: mpsc::Receiver<Vec<f32>>,
    mic_rate: u32,
    on_level: Arc<dyn Fn(f32) + Send + Sync>,
) {
    let mut apm = processing();
    let mut resampler = Resampler::new(mic_rate, RATE, 1);
    let mut raw = vec![0f32; RATE as usize / 10];
    let mut capture: Vec<f32> = Vec::with_capacity(TEN_MS * 4);
    let mut render: Vec<f32> = Vec::with_capacity(TEN_MS * 4);
    let mut out10 = vec![0f32; TEN_MS];
    let mut scratch = vec![0f32; TEN_MS];
    let mut frame: Vec<f32> = Vec::with_capacity(FRAME);
    let mut level_sum = 0f32;
    let mut level_n = 0usize;
    let mut level_at = Instant::now();

    while !live.stop.load(Ordering::Acquire) {
        // Образец эха — раньше захвата: обработке нужно знать, что играло.
        while let Ok(block) = render_rx.try_recv() {
            render.extend_from_slice(&block);
        }
        while render.len() >= TEN_MS {
            let _ = apm.process_render_f32(&[&render[..TEN_MS]], &mut [&mut scratch[..]]);
            render.drain(..TEN_MS);
        }

        let got = mic_rx.pop_slice(&mut raw);
        if got > 0 {
            resampler.process(&raw[..got], &mut capture);
        }
        while capture.len() >= TEN_MS {
            if apm
                .process_capture_f32(&[&capture[..TEN_MS]], &mut [&mut out10[..]])
                .is_err()
            {
                out10.copy_from_slice(&capture[..TEN_MS]);
            }
            capture.drain(..TEN_MS);
            level_sum += out10.iter().map(|s| s * s).sum::<f32>();
            level_n += TEN_MS;
            frame.extend_from_slice(&out10);
            if frame.len() >= FRAME {
                if !live.muted.load(Ordering::Acquire) {
                    if let Err(err) = engine.send_pcm(Track::Audio, &frame[..FRAME]) {
                        tracing::debug!(%err, "кадр микрофона не ушёл");
                    }
                }
                if live.monitor.load(Ordering::Acquire) {
                    let mut buf = live.monitor_buf.lock();
                    buf.extend(frame[..FRAME].iter().copied());
                    // Не копим больше 200 мс — иначе эхо самого себя уплывёт.
                    let cap = RATE as usize / 5;
                    while buf.len() > cap {
                        buf.pop_front();
                    }
                }
                frame.drain(..FRAME);
            }
        }

        if level_at.elapsed() >= LEVEL_EVERY && level_n > 0 {
            let rms = (level_sum / level_n as f32).sqrt();
            let muted = live.muted.load(Ordering::Acquire);
            on_level(if muted { 0.0 } else { rms });
            level_sum = 0.0;
            level_n = 0;
            level_at = Instant::now();
        }
        thread::sleep(WORKER_STEP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_webview_match_system_names() {
        assert_eq!(normalize("RØDE PodMic USB (19f7:0029)"), "røde podmic usb");
        assert_eq!(
            normalize("По умолчанию - Микрофон (Realtek(R) Audio)"),
            "микрофон (realtek(r) audio)"
        );
        assert_eq!(
            normalize("MacBook Air Microphone"),
            "macbook air microphone"
        );
        assert_eq!(normalize("  "), "");
    }

    #[test]
    fn same_rate_passes_through() {
        let mut r = Resampler::new(48_000, 48_000, 2);
        let mut out = Vec::new();
        r.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn resampling_keeps_length_ratio_over_many_chunks() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        let chunk = vec![0.5f32; 441];
        for _ in 0..100 {
            r.process(&chunk, &mut out);
        }
        // Секунда на входе — секунда на выходе, с точностью до пары отсчётов.
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        // Первые отсчёты смешаны с тишиной до начала — дальше ровно.
        assert!(out.iter().skip(2).all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn downsampling_works_too() {
        let mut r = Resampler::new(48_000, 44_100, 2);
        let mut out = Vec::new();
        for _ in 0..50 {
            r.process(&vec![0.25f32; 960 * 2], &mut out);
        }
        assert!(
            (out.len() as i64 / 2 - 44_100).abs() <= 2,
            "{}",
            out.len() / 2
        );
    }

    #[test]
    fn echo_canceller_runs_on_ten_ms_frames() {
        let mut apm = processing();
        let render = vec![0.1f32; TEN_MS];
        let mut sink = vec![0f32; TEN_MS];
        apm.process_render_f32(&[&render], &mut [&mut sink[..]])
            .unwrap();
        let mut out = vec![0f32; TEN_MS];
        apm.process_capture_f32(&[&render], &mut [&mut out[..]])
            .unwrap();
    }
}
