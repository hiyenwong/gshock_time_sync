use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
};
use crossbeam_channel::{unbounded, Receiver, Sender};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use gshock_sync_core::{
    envelope_from_symbol, frame_progress, symbol_duty_cycle, BpcEncoder, HarmonicSquareGenerator,
    JjyEncoder, Protocol, SyncEngine, WwvbEncoder,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph};
use ratatui::Terminal;

#[derive(Debug, Clone)]
struct AppState {
    protocol: Protocol,
    gain: f32,
    freq_offset_hz: f32,
    virtual_tz_hours: i32,
    now_utc: DateTime<Utc>,
    tx_time_utc: DateTime<Utc>,
    duty_cycle: f32,
    sample_rate_hz: u32,
    base_frequency_hz: f32,
}

impl Default for AppState {
    fn default() -> Self {
        let now = Utc::now();
        Self {
            protocol: Protocol::Bpc,
            gain: 0.35,
            freq_offset_hz: 0.0,
            virtual_tz_hours: 0,
            now_utc: now,
            tx_time_utc: now,
            duty_cycle: 0.0,
            sample_rate_hz: 48_000,
            base_frequency_hz: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum AudioCommand {
    SetProtocol(Protocol),
    SetGain(f32),
    SetFreqOffset(f32),
    SetVirtualTz(i32),
    Stop,
}

#[derive(Debug, Clone, Copy)]
struct AudioRuntime {
    protocol: Protocol,
    gain: f32,
    freq_offset_hz: f32,
    virtual_tz_hours: i32,
}

struct TerminalGuard;

impl TerminalGuard {
    fn activate() -> Result<Self> {
        enable_raw_mode().context("failed to enable raw mode")?;
        execute!(io::stdout(), EnterAlternateScreen).context("failed to enter alternate screen")?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

fn main() -> Result<()> {
    let shared = Arc::new(Mutex::new(AppState::default()));
    let (tx_cmd, rx_cmd) = unbounded::<AudioCommand>();

    let audio_shared = Arc::clone(&shared);
    let audio_handle = thread::spawn(move || run_audio(audio_shared, rx_cmd));

    let _guard = TerminalGuard::activate()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;

    let tui_result = run_tui_loop(&mut terminal, shared, tx_cmd.clone());
    let _ = tx_cmd.send(AudioCommand::Stop);

    let audio_result = match audio_handle.join() {
        Ok(result) => result,
        Err(_) => Err(anyhow!("audio thread panicked")),
    };

    tui_result?;
    audio_result
}

fn run_tui_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    shared: Arc<Mutex<AppState>>,
    tx_cmd: Sender<AudioCommand>,
) -> Result<()> {
    let tick = Duration::from_millis(50);
    let mut last_tick = Instant::now();

    loop {
        let snapshot = {
            let guard = shared.lock().expect("app state poisoned");
            guard.clone()
        };

        terminal.draw(|f| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .margin(1)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(7),
                    Constraint::Length(4),
                    Constraint::Min(3),
                ])
                .split(f.area());

            let progress = frame_progress(snapshot.protocol, snapshot.tx_time_utc).clamp(0.0, 1.0) as f64;
            let gauge_title = format!(
                "Frame {}s progress",
                snapshot.protocol.frame_len_seconds()
            );

            let gauge = Gauge::default()
                .block(Block::default().borders(Borders::ALL).title(gauge_title))
                .ratio(progress)
                .label(format!("{:.1}%", progress * 100.0));
            f.render_widget(gauge, chunks[0]);

            let status = Paragraph::new(format!(
                "Protocol: {}\nTarget: {:.1} Hz (offset {:+.1} Hz)\nBase: {:.2} Hz | SampleRate: {} Hz\nDuty: {:.2} | Gain: {:.2}",
                snapshot.protocol,
                snapshot.protocol.target_frequency_hz(),
                snapshot.freq_offset_hz,
                snapshot.base_frequency_hz,
                snapshot.sample_rate_hz,
                snapshot.duty_cycle,
                snapshot.gain
            ))
            .block(Block::default().borders(Borders::ALL).title("Signal"));
            f.render_widget(status, chunks[1]);

            let clocks = Paragraph::new(format!(
                "System UTC: {}\nTX UTC (virtual tz): {} (UTC {:+})",
                snapshot.now_utc.format("%Y-%m-%d %H:%M:%S%.3f"),
                snapshot.tx_time_utc.format("%Y-%m-%d %H:%M:%S%.3f"),
                snapshot.virtual_tz_hours
            ))
            .block(Block::default().borders(Borders::ALL).title("Time"));
            f.render_widget(clocks, chunks[2]);

            let help = Paragraph::new(
                "q: quit  j/k: next/prev protocol  h/l: gain -/+\n- / =: freq offset -/+  [ / ]: virtual tz -/+",
            )
            .block(Block::default().borders(Borders::ALL).title("Vim Keys"));
            f.render_widget(help, chunks[3]);
        })?;

        let timeout = tick
            .checked_sub(last_tick.elapsed())
            .unwrap_or_else(|| Duration::from_millis(0));

        if event::poll(timeout)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') => {
                        let _ = tx_cmd.send(AudioCommand::Stop);
                        break;
                    }
                    KeyCode::Char('j') => {
                        let next = cycle_protocol(snapshot.protocol, true);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.protocol = next;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetProtocol(next));
                    }
                    KeyCode::Char('k') => {
                        let next = cycle_protocol(snapshot.protocol, false);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.protocol = next;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetProtocol(next));
                    }
                    KeyCode::Char('h') => {
                        let gain = (snapshot.gain - 0.05).clamp(0.0, 2.0);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.gain = gain;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetGain(gain));
                    }
                    KeyCode::Char('l') => {
                        let gain = (snapshot.gain + 0.05).clamp(0.0, 2.0);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.gain = gain;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetGain(gain));
                    }
                    KeyCode::Char('-') => {
                        let offset = (snapshot.freq_offset_hz - 10.0).clamp(-2_000.0, 2_000.0);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.freq_offset_hz = offset;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetFreqOffset(offset));
                    }
                    KeyCode::Char('=') => {
                        let offset = (snapshot.freq_offset_hz + 10.0).clamp(-2_000.0, 2_000.0);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.freq_offset_hz = offset;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetFreqOffset(offset));
                    }
                    KeyCode::Char('[') => {
                        let tz = (snapshot.virtual_tz_hours - 1).clamp(-12, 14);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.virtual_tz_hours = tz;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetVirtualTz(tz));
                    }
                    KeyCode::Char(']') => {
                        let tz = (snapshot.virtual_tz_hours + 1).clamp(-12, 14);
                        {
                            let mut guard = shared.lock().expect("app state poisoned");
                            guard.virtual_tz_hours = tz;
                        }
                        let _ = tx_cmd.send(AudioCommand::SetVirtualTz(tz));
                    }
                    _ => {}
                }
            }
        }

        if last_tick.elapsed() >= tick {
            let now = Utc::now();
            let mut guard = shared.lock().expect("app state poisoned");
            guard.now_utc = now;
            guard.tx_time_utc = now + ChronoDuration::hours(guard.virtual_tz_hours as i64);
            last_tick = Instant::now();
        }
    }

    Ok(())
}

fn cycle_protocol(current: Protocol, next: bool) -> Protocol {
    let list = [
        Protocol::Bpc,
        Protocol::Jjy40,
        Protocol::Jjy60,
        Protocol::Wwvb,
    ];
    let idx = list.iter().position(|p| *p == current).unwrap_or(0);
    if next {
        list[(idx + 1) % list.len()]
    } else {
        list[(idx + list.len() - 1) % list.len()]
    }
}

fn run_audio(shared: Arc<Mutex<AppState>>, rx_cmd: Receiver<AudioCommand>) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no output audio device found"))?;

    let supported = select_stream_config(&device)?;
    let sample_format = supported.sample_format();
    let config = supported.config();

    {
        let mut guard = shared.lock().expect("app state poisoned");
        guard.sample_rate_hz = config.sample_rate.0;
    }

    let initial = {
        let guard = shared.lock().expect("app state poisoned");
        AudioRuntime {
            protocol: guard.protocol,
            gain: guard.gain,
            freq_offset_hz: guard.freq_offset_hz,
            virtual_tz_hours: guard.virtual_tz_hours,
        }
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stream = match sample_format {
        SampleFormat::F32 => build_stream::<f32>(
            &device,
            &config,
            shared,
            rx_cmd,
            initial,
            Arc::clone(&stop_flag),
        )?,
        SampleFormat::I16 => build_stream::<i16>(
            &device,
            &config,
            shared,
            rx_cmd,
            initial,
            Arc::clone(&stop_flag),
        )?,
        SampleFormat::U16 => build_stream::<u16>(
            &device,
            &config,
            shared,
            rx_cmd,
            initial,
            Arc::clone(&stop_flag),
        )?,
        other => return Err(anyhow!("unsupported sample format: {other:?}")),
    };

    stream.play().context("failed to start output stream")?;

    while !stop_flag.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(100));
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
    shared: Arc<Mutex<AppState>>,
    rx_cmd: Receiver<AudioCommand>,
    mut runtime: AudioRuntime,
    stop_flag: Arc<AtomicBool>,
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

    let mut generator = HarmonicSquareGenerator::new(
        sample_rate_hz,
        runtime.protocol.target_frequency_hz() + runtime.freq_offset_hz,
        runtime.gain,
    );

    let err_fn = |err| eprintln!("audio stream error: {err}");

    let stream = device.build_output_stream(
        config,
        move |output: &mut [T], _| {
            while let Ok(cmd) = rx_cmd.try_recv() {
                match cmd {
                    AudioCommand::SetProtocol(p) => runtime.protocol = p,
                    AudioCommand::SetGain(g) => runtime.gain = g,
                    AudioCommand::SetFreqOffset(o) => runtime.freq_offset_hz = o,
                    AudioCommand::SetVirtualTz(tz) => runtime.virtual_tz_hours = tz,
                    AudioCommand::Stop => {
                        stop_flag.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            }

            generator.update_gain(runtime.gain);
            let target = runtime.protocol.target_frequency_hz() + runtime.freq_offset_hz;
            generator.update_target_frequency(target);

            let now_utc = Utc::now();
            let tx_time_utc = now_utc + ChronoDuration::hours(runtime.virtual_tz_hours as i64);

            let symbol = match runtime.protocol {
                Protocol::Bpc => bpc.pulse_at(tx_time_utc),
                Protocol::Jjy40 => jjy40.pulse_at(tx_time_utc),
                Protocol::Jjy60 => jjy60.pulse_at(tx_time_utc),
                Protocol::Wwvb => wwvb.pulse_at(tx_time_utc),
            };

            let envelope = envelope_from_symbol(runtime.protocol, symbol, tx_time_utc);
            let sample_value = generator.next_sample(envelope);

            for frame in output.chunks_mut(channels) {
                let value: T = T::from_sample(sample_value);
                for sample in frame {
                    *sample = value;
                }
            }

            if let Ok(mut guard) = shared.lock() {
                guard.protocol = runtime.protocol;
                guard.gain = runtime.gain;
                guard.freq_offset_hz = runtime.freq_offset_hz;
                guard.virtual_tz_hours = runtime.virtual_tz_hours;
                guard.now_utc = now_utc;
                guard.tx_time_utc = tx_time_utc;
                guard.duty_cycle = symbol_duty_cycle(runtime.protocol, symbol);
                guard.sample_rate_hz = sample_rate_hz;
                guard.base_frequency_hz = generator.base_frequency_hz();
            }
        },
        err_fn,
        None,
    )?;

    Ok(stream)
}
