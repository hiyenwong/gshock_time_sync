# gshock-sync

- 中文请看: [中文](#中文)
- English: [English](#english)
- 日本語: [日本語](#日本語)

---

## 中文

### 项目简介
`gshock-sync` 是一个 Rust 工具集，通过电脑声卡输出音频信号，利用扬声器线圈谐波电磁场，模拟 BPC/JJY/WWVB 授时协议，辅助 G-Shock 手表对时。

### 功能
- 协议: `BPC` / `JJY-40` / `JJY-60` / `WWVB`
- TUI: `ratatui`
- GUI: `egui/eframe`
- 音频后端: `cpal`（采样率自动协商，优先 96k/48k/44.1k）

### 68.5 kHz 模拟原理
使用“基频方波 + 三次谐波”逼近目标频率：
- 计算基频 `F_b`，满足 `3 * F_b ≈ F_t` 且 `F_b < Fs/2`
- 输出方波（含奇次谐波）
- 用协议占空比做包络门控

### 运行
```bash
cargo check
cargo run -p gshock-sync-gui
# 或
cargo run -p gshock-sync-tui
```

### GUI 参数说明
- `Country/Protocol`: 发送协议
- `Gain`: 输出增益（过小收不到，过大易失真）
- `Freq Offset (Hz)`: 目标频率微调
- `Virtual TZ (hours)`: 发送时间时区偏移（中国发 JJY 可尝试 `+1`）
- `Start Sync` / `Stop Sync`: 开始/停止发码

### 手表同步步骤
1. 手表进入手动接收模式
2. 手表靠近扬声器（建议 0-3 cm）
3. 选择协议，点击 `Start Sync`
4. 等待 2-5 分钟
5. 失败时微调 Gain/Offset，调整位置和方向

### 注意
- 本项目用于个人研究与实验
- 不保证所有型号稳定成功
- 请遵守当地法规

---

## English

### Overview
`gshock-sync` is a Rust toolkit that outputs audio via your sound card and uses harmonic near-field coupling from the speaker coil to emulate BPC/JJY/WWVB time signals for G-Shock synchronization.

### Features
- Protocols: `BPC`, `JJY-40`, `JJY-60`, `WWVB`
- TUI: `ratatui`
- GUI: `egui/eframe`
- Audio backend: `cpal` (auto sample-rate negotiation, prefers 96k/48k/44.1k)

### How 68.5 kHz is emulated
It uses a square-wave harmonic approach:
- find base frequency `F_b` with `3 * F_b ≈ F_t` and `F_b < Fs/2`
- generate square wave (contains odd harmonics)
- apply protocol pulse envelope (duty-cycle gating)

### Run
```bash
cargo check
cargo run -p gshock-sync-gui
# or
cargo run -p gshock-sync-tui
```

### GUI parameters
- `Country/Protocol`: protocol selection
- `Gain`: output amplitude multiplier
- `Freq Offset (Hz)`: fine frequency trim
- `Virtual TZ (hours)`: transmitted-time timezone offset (for JJY from China, try `+1`)
- `Start Sync` / `Stop Sync`: start/stop transmission

### Watch sync steps
1. Put the watch into manual receive mode
2. Place it near the speaker (recommended 0-3 cm)
3. Select protocol and click `Start Sync`
4. Keep still for 2-5 minutes
5. If failed, tune gain/offset and adjust position

### Notes
- For research/personal use
- Success depends on speaker/device/watch/environment
- Follow local regulations

---

## 日本語

### 概要
`gshock-sync` は Rust 製ツールで、PC の音声出力とスピーカーコイルの高調波近傍電磁結合を利用し、BPC/JJY/WWVB の時刻信号を模擬して G-Shock の同期を補助します。

### 機能
- 対応プロトコル: `BPC` / `JJY-40` / `JJY-60` / `WWVB`
- TUI: `ratatui`
- GUI: `egui/eframe`
- 音声バックエンド: `cpal`（96k/48k/44.1k 優先で自動交渉）

### 68.5 kHz の模擬方法
「方形波 + 3次高調波」で近似します。
- `3 * F_b ≈ F_t` かつ `F_b < Fs/2` となる基底周波数 `F_b` を選定
- 方形波を生成（奇数次高調波を含む）
- プロトコルのデューティ制御で包絡を適用

### 実行
```bash
cargo check
cargo run -p gshock-sync-gui
# または
cargo run -p gshock-sync-tui
```

### GUI パラメータ
- `Country/Protocol`: 送信プロトコル
- `Gain`: 出力ゲイン（小さすぎると受信失敗、大きすぎると歪み）
- `Freq Offset (Hz)`: 周波数の微調整
- `Virtual TZ (hours)`: 送信時刻の時差（中国で JJY を使う場合は `+1` を試す）
- `Start Sync` / `Stop Sync`: 送信開始/停止

### 同期手順
1. 時計を手動受信モードにする
2. スピーカー近くに置く（推奨 0-3 cm）
3. プロトコルを選んで `Start Sync`
4. 2-5 分静置
5. 失敗時は Gain/Offset と位置を調整

### 注意
- 個人研究用途
- 機器や環境により成功率は変動
- 各地域の法規を遵守してください

---

## License
MIT
