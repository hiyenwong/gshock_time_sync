use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui;
use gshock_sync_core::{
    envelope_from_symbol_at_millis, BpcEncoder, HarmonicSquareGenerator, JjyEncoder, Protocol,
    PulseSymbol, SyncEngine, WwvbEncoder,
};
use strum::IntoEnumIterator;

#[derive(Debug, Clone, Copy, PartialEq)]
struct SignalConfig {
    protocol: Protocol,
    gain: f32,
    freq_offset_hz: f32,
    virtual_tz_hours: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiLanguage {
    ZhCn,
    En,
    Ja,
}

impl UiLanguage {
    fn label(self) -> &'static str {
        match self {
            UiLanguage::ZhCn => "中文",
            UiLanguage::En => "English",
            UiLanguage::Ja => "日本語",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum AudioCommand {
    SetConfig(SignalConfig),
    Stop,
}

#[derive(Debug)]
struct AudioHandle {
    tx: Sender<AudioCommand>,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<Result<()>>,
}

#[derive(Debug)]
struct GshockGuiApp {
    protocol: Protocol,
    gain: f32,
    freq_offset_hz: f32,
    virtual_tz_hours: i32,
    status: String,
    manual_lang: UiLanguage,
    auto_scan_enabled: bool,
    auto_scan_step: usize,
    auto_scan_last_tick: Instant,
    audio: Option<AudioHandle>,
}

impl Default for GshockGuiApp {
    fn default() -> Self {
        Self {
            protocol: Protocol::Bpc,
            gain: 0.35,
            freq_offset_hz: 0.0,
            virtual_tz_hours: 0,
            status: "Idle (China preset: BPC, UTC+0)".to_string(),
            manual_lang: UiLanguage::ZhCn,
            auto_scan_enabled: false,
            auto_scan_step: 0,
            auto_scan_last_tick: Instant::now(),
            audio: None,
        }
    }
}

impl Drop for GshockGuiApp {
    fn drop(&mut self) {
        self.stop_sync();
    }
}

impl eframe::App for GshockGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut changed = false;
        changed |= self.maybe_advance_auto_scan();

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("G-Shock Sync");
            ui.separator();

            let mut selected = self.protocol;
            egui::ComboBox::from_label("Country/Protocol")
                .selected_text(selected.to_string())
                .show_ui(ui, |ui| {
                    for p in Protocol::iter() {
                        ui.selectable_value(&mut selected, p, p.to_string());
                    }
                });
            if selected != self.protocol {
                self.protocol = selected;
                changed = true;
            }

            changed |= ui
                .add(egui::Slider::new(&mut self.gain, 0.0..=2.0).text("Gain"))
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.freq_offset_hz, -2_000.0..=2_000.0)
                        .text("Freq Offset (Hz)"),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.virtual_tz_hours, -12..=14)
                        .text("Virtual TZ (hours)"),
                )
                .changed();

            ui.separator();
            ui.horizontal(|ui| {
                let start_btn =
                    egui::Button::new("Start Sync").fill(egui::Color32::from_rgb(44, 160, 44));
                if ui.add_enabled(self.audio.is_none(), start_btn).clicked() {
                    match self.start_sync() {
                        Ok(()) => self.status = "Sync running".to_string(),
                        Err(err) => self.status = format!("Start failed: {err}"),
                    }
                }

                let stop_btn =
                    egui::Button::new("Stop Sync").fill(egui::Color32::from_rgb(200, 60, 60));
                if ui.add_enabled(self.audio.is_some(), stop_btn).clicked() {
                    self.stop_sync();
                    self.status = "Stopped".to_string();
                }
            });
            ui.horizontal(|ui| {
                let auto_label = if self.auto_scan_enabled {
                    "Stop Auto Scan Offset"
                } else {
                    "Start Auto Scan Offset"
                };
                let auto_fill = if self.auto_scan_enabled {
                    egui::Color32::from_rgb(170, 70, 40)
                } else {
                    egui::Color32::from_rgb(40, 120, 190)
                };
                if ui
                    .add_enabled(
                        self.audio.is_some(),
                        egui::Button::new(auto_label).fill(auto_fill),
                    )
                    .clicked()
                {
                    self.toggle_auto_scan();
                    changed = true;
                }
                ui.label(format!(
                    "Scan interval: {}s | Current scan offset: {:+.1} Hz",
                    AUTO_SCAN_INTERVAL_SECS, self.freq_offset_hz
                ));
            });

            ui.label(format!("Status: {}", self.status));
            ui.label(format!("Protocol: {}", self.protocol));
            ui.label(format!(
                "Target carrier: {:.1} Hz",
                self.protocol.target_frequency_hz()
            ));
            ui.label(format!("Gain: {:.2}", self.gain));
            ui.label(format!("Offset: {:+.1} Hz", self.freq_offset_hz));
            ui.label(format!("Virtual TZ: UTC {:+}", self.virtual_tz_hours));

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("说明语言 / Manual Language / 言語:");
                egui::ComboBox::from_id_salt("manual_language")
                    .selected_text(self.manual_lang.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.manual_lang, UiLanguage::ZhCn, "中文");
                        ui.selectable_value(&mut self.manual_lang, UiLanguage::En, "English");
                        ui.selectable_value(&mut self.manual_lang, UiLanguage::Ja, "日本語");
                    });
            });

            let manual = manual_text(self.manual_lang);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_height(260.0);
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        ui.label(manual);
                    });
            });
        });

        if changed {
            self.push_config();
        }

        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

impl GshockGuiApp {
    fn current_config(&self) -> SignalConfig {
        SignalConfig {
            protocol: self.protocol,
            gain: self.gain,
            freq_offset_hz: self.freq_offset_hz,
            virtual_tz_hours: self.virtual_tz_hours,
        }
    }

    fn start_sync(&mut self) -> Result<()> {
        if self.audio.is_some() {
            return Ok(());
        }

        let (tx, rx) = unbounded::<AudioCommand>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let initial = self.current_config();

        let join = thread::spawn(move || run_audio_thread(rx, stop_clone, initial));

        tx.send(AudioCommand::SetConfig(initial)).ok();
        self.audio = Some(AudioHandle { tx, stop, join });
        Ok(())
    }

    fn stop_sync(&mut self) {
        if let Some(audio) = self.audio.take() {
            let _ = audio.tx.send(AudioCommand::Stop);
            audio.stop.store(true, Ordering::Relaxed);
            let _ = audio.join.join();
        }
        self.auto_scan_enabled = false;
    }

    fn push_config(&mut self) {
        if let Some(audio) = &self.audio {
            if audio
                .tx
                .send(AudioCommand::SetConfig(self.current_config()))
                .is_err()
            {
                self.status = "Audio thread disconnected".to_string();
                self.audio = None;
            }
        }
    }

    fn toggle_auto_scan(&mut self) {
        if self.auto_scan_enabled {
            self.auto_scan_enabled = false;
            self.status = "Auto scan stopped".to_string();
            return;
        }
        self.auto_scan_enabled = true;
        self.auto_scan_step = 0;
        self.auto_scan_last_tick = Instant::now();
        self.freq_offset_hz = AUTO_SCAN_OFFSETS_HZ[self.auto_scan_step];
        self.status = format!("Auto scan running (offset {:+.1} Hz)", self.freq_offset_hz);
    }

    fn maybe_advance_auto_scan(&mut self) -> bool {
        if !self.auto_scan_enabled {
            return false;
        }
        if self.audio.is_none() {
            self.auto_scan_enabled = false;
            return false;
        }
        if self.auto_scan_last_tick.elapsed() < Duration::from_secs(AUTO_SCAN_INTERVAL_SECS) {
            return false;
        }

        self.auto_scan_step = (self.auto_scan_step + 1) % AUTO_SCAN_OFFSETS_HZ.len();
        self.freq_offset_hz = AUTO_SCAN_OFFSETS_HZ[self.auto_scan_step];
        self.auto_scan_last_tick = Instant::now();
        self.status = format!("Auto scan running (offset {:+.1} Hz)", self.freq_offset_hz);
        true
    }
}

const AUTO_SCAN_INTERVAL_SECS: u64 = 25;
const AUTO_SCAN_OFFSETS_HZ: [f32; 9] = [
    0.0, 80.0, -80.0, 150.0, -150.0, 220.0, -220.0, 300.0, -300.0,
];

fn run_audio_thread(
    rx: Receiver<AudioCommand>,
    stop: Arc<AtomicBool>,
    initial: SignalConfig,
) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no output audio device found"))?;

    let supported = select_stream_config(&device)?;
    let sample_format = supported.sample_format();
    let config = supported.config();

    let shared_cfg = Arc::new(Mutex::new(initial));

    let stream = match sample_format {
        SampleFormat::F32 => {
            build_stream::<f32>(&device, &config, Arc::clone(&shared_cfg), Arc::clone(&stop))?
        }
        SampleFormat::I16 => {
            build_stream::<i16>(&device, &config, Arc::clone(&shared_cfg), Arc::clone(&stop))?
        }
        SampleFormat::U16 => {
            build_stream::<u16>(&device, &config, Arc::clone(&shared_cfg), Arc::clone(&stop))?
        }
        other => return Err(anyhow!("unsupported sample format: {other:?}")),
    };

    stream.play().context("failed to start output stream")?;

    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(AudioCommand::SetConfig(cfg)) => {
                if let Ok(mut guard) = shared_cfg.lock() {
                    *guard = cfg;
                }
            }
            Ok(AudioCommand::Stop) => {
                stop.store(true, Ordering::Relaxed);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }

    Ok(())
}

fn select_stream_config(device: &cpal::Device) -> Result<SupportedStreamConfig> {
    let mut ranges: Vec<_> = device
        .supported_output_configs()
        .context("failed to query output configs")?
        .collect();

    if ranges.is_empty() {
        return Err(anyhow!("device reports no output configuration"));
    }

    let preferred = [96_000, 48_000, 44_100];
    for rate in preferred {
        for range in &ranges {
            if range.min_sample_rate().0 <= rate && rate <= range.max_sample_rate().0 {
                return Ok(range.clone().with_sample_rate(cpal::SampleRate(rate)));
            }
        }
    }

    ranges.sort_by_key(|r| r.max_sample_rate().0);
    let fallback = ranges.pop().expect("ranges checked non-empty");
    Ok(fallback.with_max_sample_rate())
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    shared_cfg: Arc<Mutex<SignalConfig>>,
    stop: Arc<AtomicBool>,
) -> Result<Stream>
where
    T: Sample + SizedSample + FromSample<f32>,
{
    let sample_rate_hz = config.sample_rate.0;
    let channels = config.channels as usize;

    let bpc = BpcEncoder::new();
    let jjy40 = JjyEncoder::new(Protocol::Jjy40);
    let jjy60 = JjyEncoder::new(Protocol::Jjy60);
    let wwvb = WwvbEncoder::new();

    let mut active_cfg = *shared_cfg.lock().expect("audio config poisoned");
    let mut generator = HarmonicSquareGenerator::new(
        sample_rate_hz,
        active_cfg.protocol.target_frequency_hz() + active_cfg.freq_offset_hz,
        active_cfg.gain,
    );
    let sample_rate_f32 = sample_rate_hz as f32;
    let now = Utc::now();
    let mut utc_second = now.timestamp();
    let mut sample_in_second =
        ((now.timestamp_subsec_nanos() as f64 / 1_000_000_000.0) * sample_rate_hz as f64) as u32;
    if sample_in_second >= sample_rate_hz {
        sample_in_second = sample_rate_hz - 1;
    }
    let mut current_symbol = resolve_symbol(
        active_cfg.protocol,
        active_cfg.virtual_tz_hours,
        utc_second,
        &bpc,
        &jjy40,
        &jjy60,
        &wwvb,
    );

    let err_fn = |err| eprintln!("audio stream error: {err}");

    let stream = device.build_output_stream(
        config,
        move |output: &mut [T], _| {
            if stop.load(Ordering::Relaxed) {
                let zero: T = T::from_sample(0.0);
                output.fill(zero);
                return;
            }

            if let Ok(cfg) = shared_cfg.lock() {
                if *cfg != active_cfg {
                    active_cfg = *cfg;
                    generator.update_gain(active_cfg.gain);
                    generator.update_target_frequency(
                        active_cfg.protocol.target_frequency_hz() + active_cfg.freq_offset_hz,
                    );
                    current_symbol = resolve_symbol(
                        active_cfg.protocol,
                        active_cfg.virtual_tz_hours,
                        utc_second,
                        &bpc,
                        &jjy40,
                        &jjy60,
                        &wwvb,
                    );
                }
            }

            for frame in output.chunks_mut(channels) {
                if sample_in_second == 0 {
                    current_symbol = resolve_symbol(
                        active_cfg.protocol,
                        active_cfg.virtual_tz_hours,
                        utc_second,
                        &bpc,
                        &jjy40,
                        &jjy60,
                        &wwvb,
                    );
                }

                let ms = sample_in_second as f32 * (1000.0 / sample_rate_f32);
                let envelope =
                    envelope_from_symbol_at_millis(active_cfg.protocol, current_symbol, ms);
                let sample_value = generator.next_sample(envelope);
                let value: T = T::from_sample(sample_value);
                for sample in frame {
                    *sample = value;
                }

                sample_in_second += 1;
                if sample_in_second >= sample_rate_hz {
                    sample_in_second = 0;
                    utc_second += 1;
                }
            }
        },
        err_fn,
        None,
    )?;

    Ok(stream)
}

fn resolve_symbol(
    protocol: Protocol,
    virtual_tz_hours: i32,
    utc_second: i64,
    bpc: &BpcEncoder,
    jjy40: &JjyEncoder,
    jjy60: &JjyEncoder,
    wwvb: &WwvbEncoder,
) -> PulseSymbol {
    let tx_second = utc_second + (virtual_tz_hours as i64) * 3600;
    let dt = DateTime::<Utc>::from_timestamp(tx_second, 0).unwrap_or_else(Utc::now);
    match protocol {
        Protocol::Bpc => bpc.pulse_at(dt),
        Protocol::Jjy40 => jjy40.pulse_at(dt),
        Protocol::Jjy60 => jjy60.pulse_at(dt),
        Protocol::Wwvb => wwvb.pulse_at(dt),
    }
}

fn main() -> Result<()> {
    let options = eframe::NativeOptions::default();
    eframe::run_native(
        "gshock-sync",
        options,
        Box::new(|cc| {
            configure_cjk_fonts(&cc.egui_ctx);
            Ok(Box::new(GshockGuiApp::default()))
        }),
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
}

fn configure_cjk_fonts(ctx: &egui::Context) {
    let candidates = [
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/Hiragino Sans W3.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        // Common Linux fallbacks
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJKSC-Regular.otf",
    ];

    let Some(path) = candidates.iter().find(|p| Path::new(p).exists()) else {
        return;
    };

    let Ok(bytes) = fs::read(path) else {
        return;
    };

    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("cjk".to_string(), egui::FontData::from_owned(bytes).into());

    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        family.insert(0, "cjk".to_string());
    }
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        family.push("cjk".to_string());
    }

    ctx.set_fonts(fonts);
}

fn manual_text(lang: UiLanguage) -> &'static str {
    match lang {
        UiLanguage::ZhCn => {
            "【运行步骤】
1) 选择 Country/Protocol（BPC / JJY-40 / JJY-60 / WWVB）。
2) 调整 Gain、Freq Offset、Virtual TZ。
3) 点击绿色 Start Sync 开始发码；点击红色 Stop Sync 停止。
4) 手表进入手动接收模式后，放到扬声器附近（建议 0-3cm），保持 2-5 分钟。

【参数说明】
- Country/Protocol: 选择发送协议与国家电波标准。
- Gain: 输出增益（音量倍率）。过小可能收不到，过大可能失真。
- Freq Offset (Hz): 在目标频率上加减偏移，用于微调最佳接收点。
- Virtual TZ (hours): 虚拟时区偏移。发送时间 = 系统 UTC + 偏移。
  例如在中国发 JJY，可尝试 +1 小时以匹配日本时区设置。
- Status: 当前同步状态（Idle / Sync running / Stopped）。
- Target carrier: 当前协议目标载波频率（Hz）。

【建议】
- 优先从 Gain=0.30~0.50、Offset=0 开始。
- 若失败：微调 Offset（±10~100Hz）、移动手表位置、降低环境噪声。"
        }
        UiLanguage::En => {
            "[How To Run]
1) Select Country/Protocol (BPC / JJY-40 / JJY-60 / WWVB).
2) Adjust Gain, Freq Offset, and Virtual TZ.
3) Click green Start Sync to transmit; click red Stop Sync to stop.
4) Put the watch in manual receive mode, place it near the speaker
   (recommended 0-3 cm), and keep it still for 2-5 minutes.

[Parameter Meanings]
- Country/Protocol: Radio-time protocol to transmit.
- Gain: Output amplitude multiplier. Too low may fail; too high may distort.
- Freq Offset (Hz): Frequency trim around the target carrier.
- Virtual TZ (hours): Time offset applied to transmitted time.
  Example: when transmitting JJY from China, try +1 hour.
- Status: Current app state (Idle / Sync running / Stopped).
- Target carrier: Target carrier frequency for selected protocol.

[Tips]
- Start with Gain=0.30~0.50 and Offset=0.
- If receive fails: tune Offset (±10~100 Hz), move watch position,
  and reduce ambient noise."
        }
        UiLanguage::Ja => {
            "【使い方】
1) Country/Protocol（BPC / JJY-40 / JJY-60 / WWVB）を選択します。
2) Gain、Freq Offset、Virtual TZ を調整します。
3) 緑の Start Sync で送信開始、赤の Stop Sync で停止します。
4) 時計を手動受信モードにして、スピーカーの近く（推奨 0-3cm）に置き、
   2-5 分ほど動かさず待ちます。

【各パラメータ】
- Country/Protocol: 送信する標準電波プロトコル。
- Gain: 出力ゲイン（音量倍率）。低すぎると受信失敗、高すぎると歪む可能性。
- Freq Offset (Hz): 目標周波数に対する微調整オフセット。
- Virtual TZ (hours): 送信時刻に加える時差。
  例：中国で JJY を使う場合は +1 時間を試してください。
- Status: 現在の状態（Idle / Sync running / Stopped）。
- Target carrier: 選択中プロトコルの目標搬送周波数。

【コツ】
- まず Gain=0.30~0.50、Offset=0 から開始。
- 失敗時は Offset（±10~100Hz）を調整し、時計位置を変え、
  周囲ノイズを減らしてください。"
        }
    }
}
