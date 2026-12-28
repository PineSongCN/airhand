//! 硬件编码器复用池（Windows）：切显示器时旧管线拆、新管线建，贵的是硬件编码器初始化
//! （激活、媒体类型协商、冒烟帧、LTR 探针，实测 51–2423 ms）。健康的编码器放回池里，
//! 下次同规格命中时只做 FLUSH + 重新武装输入流 + 重置状态（毫秒级），整段初始化省掉。
//!
//! 池键不含码率：码率变化在活编码器上走 codec API 直接生效（见 [`VideoEncoder::set_bitrate`]）。
//!
//! GPU 零拷贝编码器绑定创建它的采集设备实例；切回同一显示器时旧订阅已拆、新采集会开新设备
//! （source 编号必变），所以键用显卡 LUID，take 时绑定对不上就重绑（重建 [`GpuInput`] +
//! 重发 `SET_D3D_MANAGER`）。重绑或重启流失败就丢弃池内编码器，调用方照常走新建路径。
//!
//! 线程安全：管线线程都是 MTA（`ensure_init` 里 `COINIT_MULTITHREADED`），MFT 与 D3D 对象
//! 是 free-threaded COM（见 `MfEncoder` 的 `unsafe impl Send`），跨 MTA 移动安全。池的
//! `Mutex` 只保护簿记，编码器对象同一时刻只在一根管线线程手里。

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex};

use airhand_proto::session::Codec;
use anyhow::Result;

use super::mf::{GpuInput, MfEncoder, ensure_init};
use super::VideoEncoder;
use crate::host::capture::GpuFrame;

/// 空闲编码器的上限：每个规格一个、总共四个。空闲的也占着硬件编码器会话（没发
/// END_STREAMING），上限要给在编的路数留出余量
const MAX_PER_KEY: usize = 1;
const MAX_IDLE: usize = 4;

#[derive(PartialEq, Eq, Hash, Debug)]
struct Key {
    codec: Codec,
    w: u32,
    h: u32,
    fps: u8,
    /// GPU 零拷贝：采集设备所在显卡的 LUID；内存路径是 None
    luid: Option<u64>,
}

static POOL: LazyLock<Mutex<HashMap<Key, Vec<MfEncoder>>>> = LazyLock::new(Default::default);

/// 从池里取一个同规格的编码器（[`super::mf::MfEncoder::new`] 的免初始化替代）。
/// 没有、或重绑/重启流不过去：返回 None（池内那个已拆掉），调用方照常新建。
/// `cancel` 换成取用方管线的停止令牌：池里那个带的是上一根管线的，留着会立刻误判成"管线停了"
pub(super) fn take(
    codec: Codec,
    w: u32,
    h: u32,
    fps: u8,
    gpu: Option<&GpuFrame>,
    cancel: Option<Arc<AtomicBool>>,
) -> Option<MfEncoder> {
    let key = Key {
        codec,
        w,
        h,
        fps,
        luid: gpu.map(|g| g.d3d().luid()),
    };
    let mut enc = POOL.lock().unwrap().get_mut(&key).and_then(Vec::pop)?;
    enc.cancel = cancel;
    // 命中路径不走 `MfEncoder::new`，那里的线程初始化被跳过了，这里补上
    if let Err(e) = ensure_init().and_then(|()| rebind(&mut enc, w, h, fps, gpu)) {
        tracing::warn!("pooled encoder can't be rebound, creating a new one: {e:#}");
        return None; // enc 在这里被拆掉
    }
    if let Err(e) = enc.restart_stream() {
        tracing::warn!("pooled encoder can't be restarted, creating a new one: {e:#}");
        return None; // enc 在这里被拆掉
    }
    enc.reset_for_reuse();
    Some(enc)
}

/// 放回池子：FLUSH 掉旧流排着的帧、重置状态。FLUSH 不过去或池满：不收（编码器照常拆），返回 false
pub(super) fn put(enc: MfEncoder) -> bool {
    let key = Key {
        codec: enc.info().codec,
        w: enc.info().width,
        h: enc.info().height,
        fps: enc.fps(),
        luid: enc.gpu_luid(),
    };
    let (codec, w, h, fps, gpu) = (key.codec, key.w, key.h, key.fps, key.luid.is_some());
    let mut enc = enc;
    // 拆管线时令牌已经置位，别把它存进池子（取用方会换成自己的）
    enc.cancel = None;
    if enc.flush().is_err() {
        return false;
    }
    enc.reset_for_reuse();
    let mut pool = POOL.lock().unwrap();
    let total: usize = pool.values().map(Vec::len).sum();
    let entry = pool.entry(key).or_default();
    if !accepts(entry.len(), total) {
        return false; // 池满：enc 在这里被拆
    }
    entry.push(enc);
    tracing::info!(codec = ?codec, w, h, fps, gpu, "encoder parked in the reuse pool");
    true
}

/// 还收不收得下：每个规格至多 [`MAX_PER_KEY`] 个、空闲总共至多 [`MAX_IDLE`] 个
fn accepts(per_key: usize, total: usize) -> bool {
    per_key < MAX_PER_KEY && total < MAX_IDLE
}

/// 池内编码器绑的采集设备和这次请求的对不上（切回同一显示器会开新设备实例）：
/// 重建 GPU 零拷贝那一套，再把新设备管理器发给编码器。内存路径不需要重绑
fn rebind(enc: &mut MfEncoder, w: u32, h: u32, fps: u8, gpu: Option<&GpuFrame>) -> Result<()> {
    let Some(g) = gpu else {
        return Ok(());
    };
    if enc.gpu_binding() == Some(g.source()) {
        return Ok(());
    }
    let input = GpuInput::new(g, w, h, fps)?;
    enc.set_d3d_manager(input.manager())?;
    enc.set_gpu_input(input);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 池键与请求规格一一对应：格式、尺寸、帧率、显卡任一不同都不命中；
    /// 零拷贝按 LUID 分（同一块卡上不同采集设备实例共用一个键，take 时重绑）
    #[test]
    fn key_separates_specs() {
        let key = |codec, w, h, fps, luid| Key {
            codec,
            w,
            h,
            fps,
            luid,
        };
        let base = key(Codec::H265, 1920, 1080, 30, Some(7));
        assert_eq!(base, key(Codec::H265, 1920, 1080, 30, Some(7)));
        assert_ne!(base, key(Codec::H264, 1920, 1080, 30, Some(7)));
        assert_ne!(base, key(Codec::H265, 2048, 1080, 30, Some(7)));
        assert_ne!(base, key(Codec::H265, 1920, 1080, 60, Some(7)));
        assert_ne!(base, key(Codec::H265, 1920, 1080, 30, Some(8)));
        assert_ne!(base, key(Codec::H265, 1920, 1080, 30, None));
    }

    /// 容量判定：每键一个、总共四个，超了就照常拆
    #[test]
    fn capacity_bounds() {
        assert!(accepts(0, 0));
        assert!(accepts(MAX_PER_KEY - 1, MAX_IDLE - 1));
        assert!(!accepts(MAX_PER_KEY, 0), "每键超上限不收");
        assert!(!accepts(0, MAX_IDLE), "总数超上限不收");
    }

    /// 复用回归：put→take 走真实池路径，复用后连编多帧都应成功且快（不卡死）。没有硬件编码器
    /// 的机器上跳过。守护 take 的 `restart_stream`——只 FLUSH 不重发流消息的话异步 MFT 不武装
    /// NeedInput，会卡死到超时（见 mf.rs 的 `encoder_reuse_diag` 诊断：变体 A 卡 4.5s、B 重发后毫秒级）
    #[test]
    fn pooled_reuse_encodes_multiple_frames() {
        ensure_init().unwrap();
        let (w, h) = (320u32, 240u32);
        let mut enc = match MfEncoder::new(Codec::H264, w, h, 30, 1000, None, None) {
            Ok(e) => e,
            Err(e) => {
                println!("没有硬件编码器，跳过复用回归测试：{e:#}");
                return;
            }
        };
        let black = vec![0u8; (w * h * 4) as usize];
        enc.encode(&black, true)
            .expect("新建后首次编码应成功");
        // 真实池路径：put 收进池子、take 命中（命中走 restart_stream 重新武装输入流）
        assert!(put(enc), "健康的编码器应被收进池子");
        let mut enc =
            take(Codec::H264, w, h, 30, None, None).expect("同规格 take 应命中池子");
        // 复用后连编 5 帧：每帧都应成功，且远快于卡死超时（4.5s）
        for i in 0..5 {
            let t = std::time::Instant::now();
            enc.encode(&black, i == 0)
                .unwrap_or_else(|e| panic!("复用后第 {i} 帧编码失败：{e:#}"));
            let dt = t.elapsed();
            assert!(
                dt < std::time::Duration::from_millis(1000),
                "复用后第 {i} 帧编码耗时 {dt:?}，疑似卡死（没重新武装输入流？）"
            );
            println!("复用后第 {i} 帧编码：{dt:?}");
        }
    }
}