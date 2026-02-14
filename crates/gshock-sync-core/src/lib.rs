use chrono::{DateTime, Datelike, Timelike, Utc};

pub const BPC_TARGET_HZ: f32 = 68_500.0;
pub const JJY40_TARGET_HZ: f32 = 40_000.0;
pub const JJY60_TARGET_HZ: f32 = 60_000.0;
pub const WWVB_TARGET_HZ: f32 = 60_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, strum::EnumString, strum::EnumIter)]
pub enum Protocol {
    #[strum(serialize = "BPC")]
    Bpc,
    #[strum(serialize = "JJY-40")]
    Jjy40,
    #[strum(serialize = "JJY-60")]
    Jjy60,
    #[strum(serialize = "WWVB")]
    Wwvb,
}

impl Protocol {
    pub fn frame_len_seconds(self) -> usize {
        match self {
            Protocol::Bpc => 20,
            Protocol::Jjy40 | Protocol::Jjy60 | Protocol::Wwvb => 60,
        }
    }

    pub fn target_frequency_hz(self) -> f32 {
        match self {
            Protocol::Bpc => BPC_TARGET_HZ,
            Protocol::Jjy40 => JJY40_TARGET_HZ,
            Protocol::Jjy60 => JJY60_TARGET_HZ,
            Protocol::Wwvb => WWVB_TARGET_HZ,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseSymbol {
    MarkerStart,
    MarkerEnd,
    Digit(u8),
}

impl PulseSymbol {
    pub fn duty_cycle(self) -> f32 {
        match self {
            PulseSymbol::MarkerStart => 0.85,
            PulseSymbol::MarkerEnd => 0.90,
            PulseSymbol::Digit(v) => {
                let bounded = (v & 0x03) as f32;
                0.20 + bounded * 0.15
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub protocol: Protocol,
    pub start_utc: DateTime<Utc>,
    pub symbols: Vec<PulseSymbol>,
}

pub trait SyncEngine: Send + Sync {
    fn protocol(&self) -> Protocol;
    fn frame_len_seconds(&self) -> usize {
        self.protocol().frame_len_seconds()
    }
    fn target_frequency_hz(&self) -> f32 {
        self.protocol().target_frequency_hz()
    }
    fn encode_frame(&self, aligned_time_utc: DateTime<Utc>) -> EncodedFrame;

    fn pulse_at(&self, timestamp_utc: DateTime<Utc>) -> PulseSymbol {
        let frame = self.encode_frame(timestamp_utc);
        let idx = second_index_in_frame(self.protocol(), timestamp_utc);
        frame
            .symbols
            .get(idx)
            .copied()
            .unwrap_or(PulseSymbol::Digit(0))
    }
}

pub trait TimeProtocol: SyncEngine {}
impl<T: SyncEngine + ?Sized> TimeProtocol for T {}

#[derive(Debug, Default, Clone)]
pub struct BpcEncoder;

impl BpcEncoder {
    pub fn new() -> Self {
        Self
    }

    pub fn align_frame_start(timestamp_utc: DateTime<Utc>) -> DateTime<Utc> {
        let aligned_second = timestamp_utc
            .with_nanosecond(0)
            .expect("nanosecond must be normalizable");
        let epoch_sec = aligned_second.timestamp();
        let frame_start = epoch_sec - epoch_sec.rem_euclid(20);
        DateTime::<Utc>::from_timestamp(frame_start, 0).expect("valid UTC timestamp")
    }

    fn to_quaternary_digits(value: u32, digits: usize) -> Vec<u8> {
        let mut out = vec![0_u8; digits];
        let mut v = value;
        for idx in (0..digits).rev() {
            out[idx] = (v % 4) as u8;
            v /= 4;
        }
        out
    }

    fn parity_lsb(values: &[u8]) -> u8 {
        values.iter().fold(0_u8, |acc, v| acc ^ (v & 0x01)) & 0x01
    }
}

impl SyncEngine for BpcEncoder {
    fn protocol(&self) -> Protocol {
        Protocol::Bpc
    }

    fn encode_frame(&self, aligned_time_utc: DateTime<Utc>) -> EncodedFrame {
        let frame_start = Self::align_frame_start(aligned_time_utc);

        let minute_digits = Self::to_quaternary_digits(frame_start.minute(), 3);
        let hour_digits = Self::to_quaternary_digits(frame_start.hour(), 3);
        let day_digits = Self::to_quaternary_digits(frame_start.ordinal(), 5);
        let year_digits = Self::to_quaternary_digits(frame_start.year().rem_euclid(100) as u32, 4);

        let leap = if (frame_start.year() % 4 == 0 && frame_start.year() % 100 != 0)
            || frame_start.year() % 400 == 0
        {
            1
        } else {
            0
        };

        let parity_time = Self::parity_lsb(&[
            minute_digits[0],
            minute_digits[1],
            minute_digits[2],
            hour_digits[0],
            hour_digits[1],
            hour_digits[2],
        ]);

        let parity_date = Self::parity_lsb(&[
            day_digits[0],
            day_digits[1],
            day_digits[2],
            day_digits[3],
            day_digits[4],
            year_digits[0],
            year_digits[1],
            year_digits[2],
            year_digits[3],
        ]);

        let mut symbols = Vec::with_capacity(20);
        symbols.push(PulseSymbol::MarkerStart);
        symbols.extend(minute_digits.into_iter().map(PulseSymbol::Digit));
        symbols.extend(hour_digits.into_iter().map(PulseSymbol::Digit));
        symbols.extend(day_digits.into_iter().map(PulseSymbol::Digit));
        symbols.extend(year_digits.into_iter().map(PulseSymbol::Digit));
        symbols.push(PulseSymbol::Digit(leap));
        symbols.push(PulseSymbol::Digit(parity_time));
        symbols.push(PulseSymbol::Digit(parity_date));
        symbols.push(PulseSymbol::MarkerEnd);

        debug_assert_eq!(symbols.len(), 20);

        EncodedFrame {
            protocol: Protocol::Bpc,
            start_utc: frame_start,
            symbols,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JjyEncoder {
    protocol: Protocol,
}

impl JjyEncoder {
    pub fn new(protocol: Protocol) -> Self {
        let normalized = match protocol {
            Protocol::Jjy40 | Protocol::Jjy60 => protocol,
            _ => Protocol::Jjy40,
        };
        Self {
            protocol: normalized,
        }
    }
}

impl SyncEngine for JjyEncoder {
    fn protocol(&self) -> Protocol {
        self.protocol
    }

    fn encode_frame(&self, aligned_time_utc: DateTime<Utc>) -> EncodedFrame {
        let aligned_second = aligned_time_utc
            .with_nanosecond(0)
            .expect("nanosecond must be normalizable");
        let epoch_sec = aligned_second.timestamp();
        let frame_start = epoch_sec - epoch_sec.rem_euclid(60);
        let start_utc =
            DateTime::<Utc>::from_timestamp(frame_start, 0).expect("valid UTC timestamp");

        let mut symbols = vec![PulseSymbol::Digit(0); 60];
        for marker in [0, 9, 19, 29, 39, 49, 59] {
            symbols[marker] = PulseSymbol::MarkerStart;
        }

        EncodedFrame {
            protocol: self.protocol,
            start_utc,
            symbols,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct WwvbEncoder;

impl WwvbEncoder {
    pub fn new() -> Self {
        Self
    }
}

impl SyncEngine for WwvbEncoder {
    fn protocol(&self) -> Protocol {
        Protocol::Wwvb
    }

    fn encode_frame(&self, aligned_time_utc: DateTime<Utc>) -> EncodedFrame {
        let aligned_second = aligned_time_utc
            .with_nanosecond(0)
            .expect("nanosecond must be normalizable");
        let epoch_sec = aligned_second.timestamp();
        let frame_start = epoch_sec - epoch_sec.rem_euclid(60);
        let start_utc =
            DateTime::<Utc>::from_timestamp(frame_start, 0).expect("valid UTC timestamp");

        let mut symbols = vec![PulseSymbol::Digit(0); 60];
        for marker in [0, 9, 19, 29, 39, 49, 59] {
            symbols[marker] = PulseSymbol::MarkerStart;
        }

        EncodedFrame {
            protocol: Protocol::Wwvb,
            start_utc,
            symbols,
        }
    }
}

pub fn second_index_in_frame(protocol: Protocol, timestamp_utc: DateTime<Utc>) -> usize {
    let frame_len = protocol.frame_len_seconds() as i64;
    let sec = timestamp_utc.timestamp();
    sec.rem_euclid(frame_len) as usize
}

pub fn frame_progress(protocol: Protocol, timestamp_utc: DateTime<Utc>) -> f32 {
    let frame_len = protocol.frame_len_seconds() as f32;
    let sec_in_frame = second_index_in_frame(protocol, timestamp_utc) as f32;
    let frac = timestamp_utc.timestamp_subsec_millis() as f32 / 1000.0;
    (sec_in_frame + frac) / frame_len
}

pub fn envelope_from_symbol(symbol: PulseSymbol, timestamp_utc: DateTime<Utc>) -> f32 {
    let on_ms = (symbol.duty_cycle() * 1000.0).round() as u32;
    if timestamp_utc.timestamp_subsec_millis() < on_ms {
        1.0
    } else {
        0.0
    }
}

pub fn compute_optimal_base_frequency(target_hz: f32, sample_rate_hz: u32) -> f32 {
    let fs = sample_rate_hz as f32;
    let nyquist = fs / 2.0;
    let ideal = (target_hz / 3.0).min(nyquist * 0.999);

    let max_div = (sample_rate_hz / 200).max(2);
    let mut best_fb = ideal;
    let mut best_err = (3.0 * ideal - target_hz).abs();

    for div in 2..=max_div {
        let fb = fs / div as f32;
        if fb >= nyquist {
            continue;
        }
        let err = (3.0 * fb - target_hz).abs();
        if err < best_err {
            best_fb = fb;
            best_err = err;
        }
    }

    best_fb
}

#[derive(Debug, Clone)]
pub struct HarmonicSquareGenerator {
    sample_rate_hz: f32,
    base_frequency_hz: f32,
    gain: f32,
    phase: f32,
}

impl HarmonicSquareGenerator {
    pub fn new(sample_rate_hz: u32, target_hz: f32, gain: f32) -> Self {
        let base_frequency_hz = compute_optimal_base_frequency(target_hz, sample_rate_hz);
        Self {
            sample_rate_hz: sample_rate_hz as f32,
            base_frequency_hz,
            gain,
            phase: 0.0,
        }
    }

    pub fn update_target_frequency(&mut self, target_hz: f32) {
        self.base_frequency_hz =
            compute_optimal_base_frequency(target_hz, self.sample_rate_hz as u32);
    }

    pub fn update_gain(&mut self, gain: f32) {
        self.gain = gain.clamp(0.0, 2.0);
    }

    pub fn base_frequency_hz(&self) -> f32 {
        self.base_frequency_hz
    }

    pub fn next_sample(&mut self, envelope: f32) -> f32 {
        self.phase += self.base_frequency_hz / self.sample_rate_hz;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        let square = if self.phase < 0.5 { 1.0 } else { -1.0 };
        square * self.gain * envelope
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bpc_frame_is_20_symbols() {
        let encoder = BpcEncoder::new();
        let now = DateTime::<Utc>::from_timestamp(1_736_000_007, 123_000_000).unwrap();
        let frame = encoder.encode_frame(now);
        assert_eq!(frame.symbols.len(), 20);
        assert!(matches!(
            frame.symbols.first(),
            Some(PulseSymbol::MarkerStart)
        ));
        assert!(matches!(frame.symbols.last(), Some(PulseSymbol::MarkerEnd)));
    }

    #[test]
    fn bpc_frame_alignment_drops_millis() {
        let now = DateTime::<Utc>::from_timestamp(1_736_000_019, 999_999_999).unwrap();
        let aligned = BpcEncoder::align_frame_start(now);
        assert_eq!(aligned.timestamp_subsec_nanos(), 0);
        assert_eq!(aligned.timestamp() % 20, 0);
    }

    #[test]
    fn base_frequency_respects_nyquist() {
        let fb = compute_optimal_base_frequency(BPC_TARGET_HZ, 48_000);
        assert!(fb < 24_000.0);
    }
}
