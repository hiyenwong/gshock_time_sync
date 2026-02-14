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
    // Legacy BPC-oriented duty mapping; protocol-aware mapping should use
    // `symbol_duty_cycle`.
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

pub fn symbol_on_duration_ms(protocol: Protocol, symbol: PulseSymbol) -> u32 {
    match protocol {
        Protocol::Jjy40 | Protocol::Jjy60 | Protocol::Wwvb => match symbol {
            PulseSymbol::MarkerStart | PulseSymbol::MarkerEnd => 200,
            PulseSymbol::Digit(1) => 500,
            PulseSymbol::Digit(_) => 800,
        },
        Protocol::Bpc => match symbol {
            PulseSymbol::MarkerStart => 0,
            PulseSymbol::MarkerEnd => 0,
            PulseSymbol::Digit(v) => (v.min(3) as u32 + 1) * 100,
        },
    }
}

pub fn symbol_duty_cycle(protocol: Protocol, symbol: PulseSymbol) -> f32 {
    symbol_on_duration_ms(protocol, symbol) as f32 / 1000.0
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
}

impl SyncEngine for BpcEncoder {
    fn protocol(&self) -> Protocol {
        Protocol::Bpc
    }

    fn encode_frame(&self, aligned_time_utc: DateTime<Utc>) -> EncodedFrame {
        let frame_start = Self::align_frame_start(aligned_time_utc);
        let cst = frame_start + chrono::Duration::hours(8);

        // P1: which 20s block in the minute (0, 1, 2 for sec=00/20/40).
        let p1 = ((cst.second() / 20) as u8).min(2);
        let p2 = 0_u8;

        let hour24 = cst.hour() as u8;
        let hour12 = (hour24 % 12) as u8;
        let minute = cst.minute() as u8;
        let weekday = cst.weekday().num_days_from_sunday() as u8; // 0=Sun .. 6=Sat
        let day = cst.day() as u8;
        let month = cst.month() as u8;
        let year7 = (cst.year().rem_euclid(100) as u8) & 0x7f;

        let (h3, h4) = split_4bit_to_q2(hour12);
        let (m5, m6, m7) = split_6bit_to_q3(minute);
        let (w8, w9) = split_4bit_to_q2(weekday);
        let (d11, d12, d13) = split_6bit_to_q3(day);
        let (mo14, mo15) = split_4bit_to_q2(month);
        let year_hi = (year7 >> 6) & 0x01;
        let (y16, y17, y18) = split_6bit_to_q3(year7 & 0x3f);

        let odd_1_9 = (qdigit_popcount(p1)
            + qdigit_popcount(p2)
            + qdigit_popcount(h3)
            + qdigit_popcount(h4)
            + qdigit_popcount(m5)
            + qdigit_popcount(m6)
            + qdigit_popcount(m7)
            + qdigit_popcount(w8)
            + qdigit_popcount(w9))
            % 2
            == 1;
        // P3: [AM/PM, parity over 1..9]
        let ampm = if hour24 >= 12 { 1_u8 } else { 0_u8 };
        let p3 = (ampm << 1) | u8::from(odd_1_9);

        let odd_11_18 = (qdigit_popcount(d11)
            + qdigit_popcount(d12)
            + qdigit_popcount(d13)
            + qdigit_popcount(mo14)
            + qdigit_popcount(mo15)
            + qdigit_popcount(y16)
            + qdigit_popcount(y17)
            + qdigit_popcount(y18))
            % 2
            == 1;
        // P4: [year high bit, parity over 11..18]
        let p4 = (year_hi << 1) | u8::from(odd_11_18);

        let symbols = vec![
            PulseSymbol::MarkerStart, // 00 P0
            PulseSymbol::Digit(p1),   // 01 P1
            PulseSymbol::Digit(p2),   // 02 P2
            PulseSymbol::Digit(h3),   // 03 hour high2
            PulseSymbol::Digit(h4),   // 04 hour low2
            PulseSymbol::Digit(m5),   // 05 minute high2
            PulseSymbol::Digit(m6),   // 06 minute mid2
            PulseSymbol::Digit(m7),   // 07 minute low2
            PulseSymbol::Digit(w8),   // 08 weekday high2
            PulseSymbol::Digit(w9),   // 09 weekday low2
            PulseSymbol::Digit(p3),   // 10 P3
            PulseSymbol::Digit(d11),  // 11 day high2
            PulseSymbol::Digit(d12),  // 12 day mid2
            PulseSymbol::Digit(d13),  // 13 day low2
            PulseSymbol::Digit(mo14), // 14 month high2
            PulseSymbol::Digit(mo15), // 15 month low2
            PulseSymbol::Digit(y16),  // 16 year low6 high2
            PulseSymbol::Digit(y17),  // 17 year low6 mid2
            PulseSymbol::Digit(y18),  // 18 year low6 low2
            PulseSymbol::Digit(p4),   // 19 P4
        ];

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

        // JJY frame mapping (bit assignments by second index).
        // Time fields are encoded in BCD-like weighted bits.
        let minute = start_utc.minute();
        let hour = start_utc.hour();
        let yday = start_utc.ordinal();
        let year2 = (start_utc.year().rem_euclid(100)) as u32;
        let wday = start_utc.weekday().num_days_from_sunday();

        // Minute: 40,20,10,8,4,2,1 -> sec 1,2,3,5,6,7,8
        set_weighted_bcd_2digit(
            &mut symbols,
            minute,
            &[(1, 40), (2, 20), (3, 10), (5, 8), (6, 4), (7, 2), (8, 1)],
        );
        // Hour: 20,10,8,4,2,1 -> sec 12,13,15,16,17,18
        set_weighted_bcd_2digit(
            &mut symbols,
            hour,
            &[(12, 20), (13, 10), (15, 8), (16, 4), (17, 2), (18, 1)],
        );
        // Day-of-year: 200,100,80,40,20,10,8,4,2,1 -> sec 22,23,25,26,27,28,30,31,32,33
        set_weighted_bcd_3digit(
            &mut symbols,
            yday,
            &[
                (22, 200),
                (23, 100),
                (25, 80),
                (26, 40),
                (27, 20),
                (28, 10),
                (30, 8),
                (31, 4),
                (32, 2),
                (33, 1),
            ],
        );
        // Year (last two digits): 80,40,20,10,8,4,2,1 -> sec 41..48
        set_weighted_bcd_2digit(
            &mut symbols,
            year2,
            &[
                (41, 80),
                (42, 40),
                (43, 20),
                (44, 10),
                (45, 8),
                (46, 4),
                (47, 2),
                (48, 1),
            ],
        );
        // Weekday: 4,2,1 -> sec 50,51,52 (0=Sun..6=Sat)
        set_binary_bits(&mut symbols, wday, &[(50, 4), (51, 2), (52, 1)]);

        // Parity bits (PA1 hour, PA2 minute).
        let pa1 = parity_xor(&symbols, &[12, 13, 15, 16, 17, 18]);
        let pa2 = parity_xor(&symbols, &[1, 2, 3, 5, 6, 7, 8]);
        symbols[36] = PulseSymbol::Digit(pa1);
        symbols[37] = PulseSymbol::Digit(pa2);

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

pub fn envelope_from_symbol_at_millis(
    protocol: Protocol,
    symbol: PulseSymbol,
    millisecond_in_second: f32,
) -> f32 {
    let low_ms = symbol_on_duration_ms(protocol, symbol) as f32;
    if millisecond_in_second < low_ms {
        0.1
    } else {
        1.0
    }
}

pub fn envelope_from_symbol(
    protocol: Protocol,
    symbol: PulseSymbol,
    timestamp_utc: DateTime<Utc>,
) -> f32 {
    envelope_from_symbol_at_millis(
        protocol,
        symbol,
        timestamp_utc.timestamp_subsec_millis() as f32,
    )
}

pub fn compute_optimal_base_frequency(target_hz: f32, sample_rate_hz: u32) -> f32 {
    compute_optimal_base_frequency_for_harmonic(target_hz, sample_rate_hz, 3)
}

pub fn select_harmonic_order(target_hz: f32, sample_rate_hz: u32) -> u32 {
    let fs = sample_rate_hz as f32;
    let nyquist = fs / 2.0;
    let candidates = [3_u32, 5, 7, 9];

    let mut best = 3_u32;
    let mut best_score = f32::INFINITY;

    for h in candidates {
        let fb = target_hz / h as f32;
        if fb >= nyquist {
            continue;
        }

        let norm = fb / nyquist;
        // Strongly penalize base tones too close to Nyquist where DAC/speaker
        // behavior is unstable; lightly penalize very high harmonic order.
        let nyquist_penalty = if norm > 0.8 {
            (norm - 0.8) * 100_000.0
        } else {
            0.0
        };
        let harmonic_penalty = (h as f32 - 3.0) * 120.0;
        let score = nyquist_penalty + harmonic_penalty;

        if score < best_score {
            best = h;
            best_score = score;
        }
    }

    best
}

pub fn compute_optimal_base_frequency_for_harmonic(
    target_hz: f32,
    sample_rate_hz: u32,
    harmonic_order: u32,
) -> f32 {
    let fs = sample_rate_hz as f32;
    let nyquist = fs / 2.0;
    let h = harmonic_order.max(1) as f32;
    let ideal = (target_hz / h).min(nyquist * 0.999);

    let max_div = (sample_rate_hz / 200).max(2);
    let mut best_fb = ideal;
    let mut best_err = (h * ideal - target_hz).abs();

    for div in 2..=max_div {
        let fb = fs / div as f32;
        if fb >= nyquist {
            continue;
        }
        let err = (h * fb - target_hz).abs();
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
    harmonic_order: u32,
    gain: f32,
    phase: f32,
}

impl HarmonicSquareGenerator {
    pub fn new(sample_rate_hz: u32, target_hz: f32, gain: f32) -> Self {
        let harmonic_order = select_harmonic_order(target_hz, sample_rate_hz);
        let base_frequency_hz =
            compute_optimal_base_frequency_for_harmonic(target_hz, sample_rate_hz, harmonic_order);
        Self {
            sample_rate_hz: sample_rate_hz as f32,
            base_frequency_hz,
            harmonic_order,
            gain,
            phase: 0.0,
        }
    }

    pub fn update_target_frequency(&mut self, target_hz: f32) {
        self.harmonic_order = select_harmonic_order(target_hz, self.sample_rate_hz as u32);
        self.base_frequency_hz = compute_optimal_base_frequency_for_harmonic(
            target_hz,
            self.sample_rate_hz as u32,
            self.harmonic_order,
        );
    }

    pub fn update_gain(&mut self, gain: f32) {
        self.gain = gain.clamp(0.0, 2.0);
    }

    pub fn base_frequency_hz(&self) -> f32 {
        self.base_frequency_hz
    }

    pub fn harmonic_order(&self) -> u32 {
        self.harmonic_order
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

fn set_binary_bits(symbols: &mut [PulseSymbol], value: u32, slots: &[(usize, u32)]) {
    for (idx, weight) in slots {
        let bit = if value & weight != 0 { 1 } else { 0 };
        symbols[*idx] = PulseSymbol::Digit(bit);
    }
}

fn set_weighted_bcd_2digit(symbols: &mut [PulseSymbol], value: u32, slots: &[(usize, u32)]) {
    let tens = (value / 10) as u8;
    let ones = (value % 10) as u8;

    for (idx, weight) in slots {
        let bit = match *weight {
            40 => (tens & 0b100) != 0,
            20 => (tens & 0b010) != 0,
            10 => (tens & 0b001) != 0,
            8 => (ones & 0b1000) != 0,
            4 => (ones & 0b0100) != 0,
            2 => (ones & 0b0010) != 0,
            1 => (ones & 0b0001) != 0,
            80 => (tens & 0b1000) != 0,
            _ => false,
        };
        symbols[*idx] = PulseSymbol::Digit(bit as u8);
    }
}

fn set_weighted_bcd_3digit(symbols: &mut [PulseSymbol], value: u32, slots: &[(usize, u32)]) {
    let hundreds = (value / 100) as u8;
    let tens = ((value / 10) % 10) as u8;
    let ones = (value % 10) as u8;

    for (idx, weight) in slots {
        let bit = match *weight {
            200 => (hundreds & 0b10) != 0,
            100 => (hundreds & 0b01) != 0,
            80 => (tens & 0b1000) != 0,
            40 => (tens & 0b0100) != 0,
            20 => (tens & 0b0010) != 0,
            10 => (tens & 0b0001) != 0,
            8 => (ones & 0b1000) != 0,
            4 => (ones & 0b0100) != 0,
            2 => (ones & 0b0010) != 0,
            1 => (ones & 0b0001) != 0,
            _ => false,
        };
        symbols[*idx] = PulseSymbol::Digit(bit as u8);
    }
}

fn parity_xor(symbols: &[PulseSymbol], indices: &[usize]) -> u8 {
    indices.iter().fold(0_u8, |acc, idx| match symbols[*idx] {
        PulseSymbol::Digit(1) => acc ^ 1,
        _ => acc,
    })
}

fn split_4bit_to_q2(v: u8) -> (u8, u8) {
    ((v >> 2) & 0x03, v & 0x03)
}

fn split_6bit_to_q3(v: u8) -> (u8, u8, u8) {
    ((v >> 4) & 0x03, (v >> 2) & 0x03, v & 0x03)
}

fn qdigit_popcount(v: u8) -> u8 {
    ((v >> 1) & 0x01) + (v & 0x01)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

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
        assert!(matches!(frame.symbols.last(), Some(PulseSymbol::Digit(_))));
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

    #[test]
    fn jjy_frame_basic_mapping() {
        let ts = Utc
            .with_ymd_and_hms(2026, 2, 14, 12, 34, 56)
            .single()
            .unwrap();
        let enc = JjyEncoder::new(Protocol::Jjy40);
        let frame = enc.encode_frame(ts);
        assert_eq!(frame.symbols.len(), 60);
        // Markers
        assert!(matches!(frame.symbols[0], PulseSymbol::MarkerStart));
        assert!(matches!(frame.symbols[59], PulseSymbol::MarkerStart));
        // Minute=34 => 20 + 10 + 4
        assert!(matches!(frame.symbols[2], PulseSymbol::Digit(1)));
        assert!(matches!(frame.symbols[3], PulseSymbol::Digit(1)));
        assert!(matches!(frame.symbols[6], PulseSymbol::Digit(1)));
    }

    #[test]
    fn bpc_marker_has_no_low_interval() {
        assert_eq!(
            symbol_on_duration_ms(Protocol::Bpc, PulseSymbol::MarkerStart),
            0
        );
        assert_eq!(
            envelope_from_symbol_at_millis(Protocol::Bpc, PulseSymbol::MarkerStart, 50.0),
            1.0
        );
    }
}
