//! 「回复到了」的提示音（PC 端）。
//!
//! 与右下角弹框（`reply_toast`）同一道闸门：`bridge/mod.rs` 的 `waitRequest` 分支里那个
//! `if !delivered_from_outbox`。弹框窗口不出声（它之前的系统 toast 也是静音的——
//! `tauri-winrt-notification` 渲染成 `<audio silent="true"/>`），声音只从这里发一份，不会叠音。
//!
//! 默认音在进程里按公式合成——仓库不进二进制音频。自定义只认 WAV，是 winmm `PlaySoundW` 的
//! 能力边界；mp3 若真有需求，同一个 winmm 里的 MCI 能补，本轮不做。
//! 方案与取舍见 `docs/plans/2026-09-07-pc-reply-sound.md`。

use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::store::Settings;

/// 采样率。44.1 kHz 是 WAV 最没有兼容性问题的一档。
const SAMPLE_RATE: u32 = 44_100;
/// 两声上行短音：A5 与 E6，纯五度——短促、不刺耳、和别的应用的通知音都不像。
const NOTE_1_HZ: f64 = 880.0;
const NOTE_2_HZ: f64 = 1318.51;
/// 第二声起点（秒）：第一声衰到三成左右时接上，听起来是「叮-咚」而不是两下敲击。
const NOTE_2_START_S: f64 = 0.14;
/// 各自的指数衰减时间常数（秒）。第二声留得稍长，收尾更自然。
const NOTE_1_DECAY_S: f64 = 0.11;
const NOTE_2_DECAY_S: f64 = 0.14;
/// 起音（秒）：4 ms 线性上升。从 0 直接跳到峰值会有一下爆音。
const ATTACK_S: f64 = 0.004;
/// 全长（秒）。
const TOTAL_S: f64 = 0.55;
/// 末尾淡出（秒）。指数衰减到最后并不为零，硬截同样会爆音。
const TAIL_FADE_S: f64 = 0.02;
/// 总增益。两声叠加处峰值约 0.6 × 满幅，留足余量，也不至于比系统音小一圈。
const MASTER_GAIN: f64 = 0.32;

/// 自定义 WAV 的体积上限。8 MiB ≈ 47 秒的 44.1k/16bit 单声道；提示音不该更长，
/// 而且整份文件要读进内存再交给 winmm。
pub const MAX_WAV_BYTES: u64 = 8 * 1024 * 1024;

/// 这一轮该发出什么声音。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplySound {
    Silent,
    Default,
    File(String),
}

/// 决策本体（纯函数，单测在下面）。
///
/// 只有一条「不响」的闸门：这个会话开着自动回复托管——批量自动会话跑起来时几十条同时答完，
/// 响成一片没有意义。刻意**不**加「已是活动会话且窗口在前台就不响」：这是用户明确要的功能，
/// 第一次验收多半是盯着窗口等回复，加了那条第一次就听不到。
pub fn choose(settings: &Settings, session_id: &str) -> ReplySound {
    if !settings.reply_sound_enabled || is_auto_managed(settings, session_id) {
        return ReplySound::Silent;
    }
    let path = settings.reply_sound_path.trim();
    if path.is_empty() {
        ReplySound::Default
    } else {
        ReplySound::File(path.to_string())
    }
}

/// 与前端 `ci()`（`AppShell` 里那条）同一判据：`autoReplySessions[id].enabled === true`。
/// 右下角弹框（`reply_toast`）也用它——「托管的会话不叫人」这条规则只写一份。
pub(crate) fn is_auto_managed(settings: &Settings, session_id: &str) -> bool {
    settings
        .auto_reply_sessions
        .get(session_id)
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// 「回复到了」：按设置决定响不响、响什么，然后放出去。不阻塞调用方。
///
/// 自定义文件读不出来（被删了、改了名、根本不是 WAV）时**回落默认音**并记一行日志：
/// 用户要的是「有个声」，此刻宁可响错也别静默。
pub fn ring(settings: &Settings, session_id: &str) {
    let bytes = match choose(settings, session_id) {
        ReplySound::Silent => return,
        ReplySound::Default => chime_wav().to_vec(),
        ReplySound::File(path) => match load_wav(Path::new(&path)) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("[reply-sound] 自定义提示音不可用，回落默认音：{e}");
                chime_wav().to_vec()
            }
        },
    };
    play_wav_detached(bytes);
}

/// 内置提示音的 WAV 字节。进程内合成一次。
pub fn chime_wav() -> &'static [u8] {
    static CHIME: OnceLock<Vec<u8>> = OnceLock::new();
    CHIME.get_or_init(|| wav_from_pcm16(&synth_samples()))
}

/// 一个音：线性起音 × 指数衰减，基频加一点二、三次谐波——纯正弦听着像电话拨号。
fn note(t: f64, start: f64, hz: f64, decay: f64) -> f64 {
    let dt = t - start;
    if dt < 0.0 {
        return 0.0;
    }
    let attack = (dt / ATTACK_S).min(1.0);
    let envelope = attack * (-dt / decay).exp();
    let w = 2.0 * std::f64::consts::PI * hz * dt;
    envelope * (w.sin() + 0.30 * (2.0 * w).sin() + 0.12 * (3.0 * w).sin())
}

fn synth_samples() -> Vec<i16> {
    let total = (TOTAL_S * f64::from(SAMPLE_RATE)) as usize;
    (0..total)
        .map(|i| {
            let t = i as f64 / f64::from(SAMPLE_RATE);
            let mut v = note(t, 0.0, NOTE_1_HZ, NOTE_1_DECAY_S)
                + note(t, NOTE_2_START_S, NOTE_2_HZ, NOTE_2_DECAY_S);
            let remaining = TOTAL_S - t;
            if remaining < TAIL_FADE_S {
                v *= (remaining / TAIL_FADE_S).max(0.0);
            }
            (v * MASTER_GAIN * f64::from(i16::MAX))
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        })
        .collect()
}

/// 44 字节标准头 + 16-bit 单声道 PCM。
fn wav_from_pcm16(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // 单声道
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // 每秒字节数
    out.extend_from_slice(&2u16.to_le_bytes()); // 每帧字节数
    out.extend_from_slice(&16u16.to_le_bytes()); // 位深
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// 读一个用户选的 WAV。错误文案是给设置界面「试听」状态行直接显示的，要说人话。
pub fn load_wav(path: &Path) -> Result<Vec<u8>, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("读不到文件 {}：{e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} 不是文件", path.display()));
    }
    if meta.len() > MAX_WAV_BYTES {
        return Err(format!(
            "文件太大（{:.1} MiB，上限 {} MiB）：提示音不该这么长",
            meta.len() as f64 / 1_048_576.0,
            MAX_WAV_BYTES / 1_048_576
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
    ensure_wav(&bytes)?;
    Ok(bytes)
}

/// 只看 RIFF/WAVE 魔数。再往里解析 fmt 块没有意义——能不能放最终由 winmm 说了算。
fn ensure_wav(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" {
        return Err("不是 WAV 文件（仅支持 .wav；mp3 等格式请先转成 wav）".into());
    }
    if &bytes[8..12] != b"WAVE" {
        return Err("是 RIFF 容器但不是 WAVE 音频（像是 .avi / .webp 改了后缀）".into());
    }
    Ok(())
}

#[cfg(windows)]
mod winmm {
    use core::ffi::c_void;

    #[link(name = "winmm")]
    extern "system" {
        pub fn PlaySoundW(psz_sound: *const u16, hmod: *mut c_void, fdw_sound: u32) -> i32;
    }

    /// 放完再返回。
    pub const SND_SYNC: u32 = 0x0000;
    /// 放不出来就算了，别去放系统默认的「叮」——那会让「自定义文件坏了」看起来像「换了个声」。
    pub const SND_NODEFAULT: u32 = 0x0002;
    /// `psz_sound` 指向内存里的 WAV 映像而不是文件名。
    pub const SND_MEMORY: u32 = 0x0004;
}

/// 同步播完一段 WAV。`Err` 的文案给人看（「试听」状态行）。
///
/// 一个进程同时只放一段：新调用会掐掉上一段——两条回复挤在一秒内就是提示音重新起头，不叠音。
/// 用 `SND_MEMORY | SND_SYNC` 而不是 `SND_FILENAME | SND_ASYNC`：字节由本函数的调用方持有，
/// 播完才返回，不存在「winmm 还在读、缓冲区已经被释放」这一档。
#[cfg(windows)]
pub fn play_wav_blocking(bytes: &[u8]) -> Result<(), String> {
    ensure_wav(bytes)?;
    let ok = unsafe {
        winmm::PlaySoundW(
            bytes.as_ptr().cast::<u16>(),
            std::ptr::null_mut(),
            winmm::SND_MEMORY | winmm::SND_SYNC | winmm::SND_NODEFAULT,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err("系统拒绝播放这段音频（可能是不支持的 WAV 编码，或没有可用的音频设备）".into())
    }
}

#[cfg(target_os = "macos")]
pub fn play_wav_blocking(bytes: &[u8]) -> Result<(), String> {
    ensure_wav(bytes)?;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SOUND_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SOUND_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "linger-reply-{}-{seq}.wav",
        std::process::id()
    ));
    if let Err(error) = std::fs::write(&path, bytes) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("写提示音临时文件失败：{error}"));
    }
    let output = std::process::Command::new("afplay")
        .arg(&path)
        .output()
        .map_err(|e| format!("afplay 启动失败：{e}"));
    let _ = std::fs::remove_file(&path);
    let output = output?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("提示音播放失败：{}", stderr.trim()))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn play_wav_blocking(_bytes: &[u8]) -> Result<(), String> {
    Err("提示音播放只在 Windows 上实现".into())
}

/// 起一个线程放，立刻返回。「回复到了」那条路走它：桥接线程不能为一段 0.5 秒的声音停住。
pub fn play_wav_detached(bytes: Vec<u8>) {
    let spawned = std::thread::Builder::new()
        .name("linger-reply-sound".into())
        .spawn(move || {
            if let Err(e) = play_wav_blocking(&bytes) {
                eprintln!("[reply-sound] 播放失败：{e}");
            }
        });
    if let Err(e) = spawned {
        eprintln!("[reply-sound] 起播放线程失败：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linger-reply-sound-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    fn settings(enabled: bool, path: &str, auto: Value) -> Settings {
        Settings {
            reply_sound_enabled: enabled,
            reply_sound_path: path.into(),
            auto_reply_sessions: auto.as_object().cloned().unwrap_or_default(),
            ..Settings::default()
        }
    }

    #[test]
    fn the_chime_is_a_well_formed_pcm_wav() {
        let wav = chime_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32_at(wav, 16), 16, "PCM 的 fmt 块固定 16 字节");
        assert_eq!(u16_at(wav, 20), 1, "格式 1 = PCM");
        assert_eq!(u16_at(wav, 22), 1, "单声道");
        assert_eq!(u32_at(wav, 24), SAMPLE_RATE);
        assert_eq!(
            u32_at(wav, 28),
            SAMPLE_RATE * 2,
            "每秒字节数 = 采样率 × 帧字节数"
        );
        assert_eq!(u16_at(wav, 32), 2, "每帧字节数");
        assert_eq!(u16_at(wav, 34), 16, "位深");
        assert_eq!(&wav[36..40], b"data");
        let data_len = u32_at(wav, 40) as usize;
        assert_eq!(wav.len(), 44 + data_len, "data 长度字段要与实际字节数自洽");
        assert_eq!(
            u32_at(wav, 4) as usize,
            wav.len() - 8,
            "RIFF 长度 = 总长 - 8"
        );
        assert_eq!(data_len % 2, 0, "16 bit 采样不该剩半个");
    }

    #[test]
    fn the_chime_is_short_soft_and_click_free() {
        let samples = synth_samples();
        let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
        assert!(
            (0.4..=0.8).contains(&seconds),
            "提示音该是「一下」而不是一段音乐：{seconds:.2}s"
        );
        let peak = samples.iter().map(|s| i32::from(*s).abs()).max().unwrap();
        assert!(
            peak <= (f64::from(i16::MAX) * 0.8) as i32,
            "峰值 {peak} 太接近满幅，容易在有些声卡上炸"
        );
        assert!(
            peak > (f64::from(i16::MAX) * 0.3) as i32,
            "太小声就等于没响：{peak}"
        );
        // 起音：第一个采样必须是 0，头 0.5 ms 内还在爬坡，不能一上来就是峰值。
        assert_eq!(samples[0], 0);
        let head = samples[..22]
            .iter()
            .map(|s| i32::from(*s).abs())
            .max()
            .unwrap();
        assert!(
            head < peak / 4,
            "起音太陡（头 0.5 ms 峰值 {head}，全局 {peak}）"
        );
        // 收尾：最后 20 个采样要基本归零，否则硬截会爆音。
        let tail = samples[samples.len() - 20..]
            .iter()
            .map(|s| i32::from(*s).abs())
            .max()
            .unwrap();
        assert!(tail < 100, "收尾没淡到零：{tail}");
    }

    #[test]
    fn choose_is_silent_when_off_or_when_the_session_is_auto_managed() {
        let off = settings(false, "", json!({}));
        assert_eq!(choose(&off, "s1"), ReplySound::Silent);

        let managed = settings(
            true,
            "",
            json!({ "s1": { "enabled": true, "text": "继续" } }),
        );
        assert_eq!(
            choose(&managed, "s1"),
            ReplySound::Silent,
            "开着托管的会话不响"
        );
        assert_eq!(choose(&managed, "s2"), ReplySound::Default, "别的会话照响");

        let not_managed = settings(true, "", json!({ "s1": { "enabled": false } }));
        assert_eq!(
            choose(&not_managed, "s1"),
            ReplySound::Default,
            "托管条目在但没开"
        );

        let malformed = settings(true, "", json!({ "s1": { "enabled": "yes" } }));
        assert_eq!(
            choose(&malformed, "s1"),
            ReplySound::Default,
            "不是 bool 就不算开"
        );
    }

    #[test]
    fn choose_falls_back_to_the_chime_when_no_file_is_set() {
        assert_eq!(
            choose(&settings(true, "", json!({})), "s1"),
            ReplySound::Default
        );
        assert_eq!(
            choose(&settings(true, "   ", json!({})), "s1"),
            ReplySound::Default
        );
        assert_eq!(
            choose(
                &settings(true, "  C:/Windows/Media/Alarm01.wav ", json!({})),
                "s1"
            ),
            ReplySound::File("C:/Windows/Media/Alarm01.wav".into()),
            "路径去空白后原样带出"
        );
    }

    #[test]
    fn load_wav_rejects_missing_non_wav_and_oversized_files() {
        let dir = temp_dir("load");

        let missing = load_wav(&dir.join("nope.wav")).unwrap_err();
        assert!(missing.contains("读不到文件"), "{missing}");

        let garbage = dir.join("garbage.wav");
        fs::write(&garbage, [0xABu8; 44]).unwrap();
        let err = load_wav(&garbage).unwrap_err();
        assert!(err.contains("不是 WAV 文件"), "{err}");

        let avi = dir.join("video.wav");
        fs::write(&avi, b"RIFF\x00\x00\x00\x00AVI LIST........").unwrap();
        let err = load_wav(&avi).unwrap_err();
        assert!(err.contains("不是 WAVE 音频"), "{err}");
        assert_ne!(
            err,
            load_wav(&garbage).unwrap_err(),
            "两种坏法要给出不同的话"
        );

        let huge = dir.join("huge.wav");
        fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_WAV_BYTES + 1)
            .unwrap();
        let err = load_wav(&huge).unwrap_err();
        assert!(err.contains("文件太大"), "{err}");

        assert!(load_wav(&dir).unwrap_err().contains("不是文件"));

        let good = dir.join("chime.wav");
        fs::write(&good, chime_wav()).unwrap();
        assert_eq!(
            load_wav(&good).unwrap(),
            chime_wav(),
            "合成音写出去再读回来必须逐字节相等"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 真出声：让 winmm 接下这段 PCM。人耳听不听得见另说（静音、无设备都可能 TRUE 而无声），
    /// 但这是离线能拿到的最强证据。`cargo test -p linger reply_sound -- --ignored` 手动跑。
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn plays_the_default_chime_out_loud() {
        play_wav_blocking(chime_wav()).unwrap();
    }
}
