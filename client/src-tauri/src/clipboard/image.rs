//! 剪贴板图片只在内存里处理。线上是静态、无损的 RGBA8 PNG，不信任对方声称的文件大小或图片尺寸。
use std::borrow::Cow;
use std::io::Cursor;
use std::sync::Weak;
use std::sync::atomic::AtomicU64;

use airhand_link::controller::Clip;
use airhand_link::files::{RemoteFile, RemoteOffer};
use airhand_proto::files::{FileEntry, FileKind, MAX_CLIPBOARD_PNG};
use arboard::ImageData;
use tokio::sync::watch;
use tracing::warn;

use super::{POLL, hash, retry_write, sequence, with_clipboard};

const MAX_SIDE: usize = 16_384;
const MAX_RGBA: usize = 64 << 20;

fn rgba_len(width: usize, height: usize) -> Option<usize> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return None;
    }
    let n = width.checked_mul(height)?.checked_mul(4)?;
    (n <= MAX_RGBA).then_some(n)
}

// 比较尺寸和像素而不是 PNG 字节：系统剪贴板不保留编码方式。
fn pixel_hash(image: &ImageData<'_>) -> u64 {
    hash(("rgba", image.width, image.height, image.bytes.as_ref()))
}

pub(super) fn encode(image: &ImageData<'_>) -> Option<Clip> {
    let (w, h) = (image.width, image.height);
    if rgba_len(w, h)? != image.bytes.len() {
        return None;
    }
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&image.bytes).ok()?;
    writer.finish().ok()?;
    (png.len() <= MAX_CLIPBOARD_PNG).then(|| Clip::Image {
        png: png.into(),
        pixel_hash: pixel_hash(image),
    })
}

pub(crate) fn decode(data: &[u8]) -> Option<ImageData<'static>> {
    if data.len() > MAX_CLIPBOARD_PNG {
        return None;
    }
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: 16 << 20 });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    // 截图可能是 RGB / 调色板 / 16 位 / 低位深；让解码器统一归一化成 8 位带 alpha，再交给 arboard。
    decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
    let info = decoder.read_header_info().ok()?;
    let (width, height) = (info.width as usize, info.height as usize);
    // 维度边界 + RGBA 上限（4 字节/像素）；灰度图展开前也按这个上限卡住分配。
    rgba_len(width, height)?;
    let mut reader = decoder.read_info().ok()?;
    if reader.info().animation_control.is_some() {
        return None;
    }
    // ALPHA|STRIP_16 之后只可能是 Rgba（4 通道）或 GrayscaleAlpha（2 通道），都是 8 位。
    let (color, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight {
        return None;
    }
    let channels = match color {
        png::ColorType::Rgba => 4,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return None,
    };
    let expect = width.checked_mul(height)?.checked_mul(channels)?;
    if reader.output_buffer_size()? != expect {
        return None;
    }
    let mut buf = vec![0; expect];
    reader.next_frame(&mut buf).ok()?;
    reader.finish().ok()?;
    let bytes: Vec<u8> = if channels == 4 {
        buf
    } else {
        // GrayscaleAlpha -> RGBA：[g, a] -> [g, g, g, a]
        let pixels = width * height;
        let mut rgba = Vec::with_capacity(pixels * 4);
        for i in 0..pixels {
            let g = buf[i * 2];
            let a = buf[i * 2 + 1];
            rgba.extend_from_slice(&[g, g, g, a]);
        }
        rgba
    };
    Some(ImageData {
        width,
        height,
        bytes: bytes.into(),
    })
}

/// 图片模式下，收到的公告是不是单个 PNG 图片文件：是的话读回来解码成位图，能粘贴进图片软件
/// （见 `crate::clipboard` 的 `apply_files`）。其它公告仍由 [`crate::clipfiles`] 投放、粘贴时才传。
///
/// 预筛只看名字和大小，所以"名字像 PNG 却解不出像素"的也会走到这里（APNG、改名的 JPEG、损坏的）：
/// 那种情况解码失败，退回文件掉落，用户至少粘得到文件而不是旧内容（见 [`Incoming::write`]）。
pub(super) fn sniff_single_png(offer: &RemoteOffer) -> Option<RemoteFile> {
    let [file] = offer.items() else { return None };
    looks_like_png_file(file).then(|| offer.open(file.path.clone(), file.size, file.mtime))
}

/// 这一项像不像 PNG 图片文件：是文件、大小在限内、名字以 `.png` 结尾（不分大小写）。
/// 解码时还会再卡一次尺寸和格式（见 [`decode`]），这里只是便宜的预筛
fn looks_like_png_file(file: &FileEntry) -> bool {
    file.kind == FileKind::File
        && (1..=MAX_CLIPBOARD_PNG as u64).contains(&file.size)
        && std::path::Path::new(file.name())
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

/// 队列里、正在取、解码或写入的一张图片。无论成功、放不了还是中途被新内容取代，都解除对方的粘贴键等待；
/// 例外是解码失败退回文件掉落（[`Incoming::write`]）：那时由 [`crate::clipfiles`] 放好了再答，别抢在它前面。
pub(super) struct Incoming {
    pub offer: RemoteOffer,
    pub file: RemoteFile,
    /// 已经交给 [`crate::clipfiles::apply`] 去放了：回答对方的事归它（Windows 服务里是托盘）
    handed_off: bool,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.handed_off {
            self.offer.ready();
        }
    }
}

impl Incoming {
    pub(super) fn new(offer: RemoteOffer, file: RemoteFile) -> Self {
        Self {
            offer,
            file,
            handed_off: false,
        }
    }

    /// 在唯一的阻塞写任务上取图、解码、写入。新写入可立即打断网络等待；本机在传输时又复制了东西也不覆盖它。
    pub fn write(
        &mut self,
        changed: &mut watch::Receiver<()>,
        synced: &Weak<AtomicU64>,
    ) -> Option<u64> {
        let Self {
            offer,
            file,
            handed_off,
        } = self;
        // 在前一项写完之后记下序号，否则会把我们自己的前一次写入当作更新的本机复制。
        let seq = sequence();
        let current = || synced.strong_count() != 0 && offer.is_current() && sequence() == seq;
        let Some(data) = offer
            .runtime()
            .block_on(while_current(read_png(file), changed, current))
        else {
            // 被本机新复制的内容打断、或者读失败：不是解码的问题，不打警告
            return None;
        };
        let Some(image) = decode(&data) else {
            // 名字像 PNG 却解不出像素（APNG、改名的 JPEG、损坏的）：图片模式承诺过能粘贴，退回文件掉落，
            // 别让用户粘到旧内容；applied 已经在 apply_files 里记好，会话结束时撤得掉。
            // 掉落是异步放的，可能晚于排队中更新的内容才落到剪贴板上、把它盖掉，所以只在没有更新的
            // 内容排队时才退（和下面写位图的判断一样）。真交出去才标 handed_off，应答归掉落那条路，
            // 没交出去就照常由 Drop 解除对方的粘贴键等待
            if current() && !changed.has_changed().unwrap_or(true) {
                *handed_off = true;
                let offer = offer.clone();
                warn!(
                    file = file.name(),
                    "clipboard image did not decode, dropping it as a file instead"
                );
                crate::clipfiles::apply(offer);
            }
            return None;
        };
        drop(data);
        let fingerprint = pixel_hash(&image);
        retry_write(
            || !changed.has_changed().unwrap_or(true) && current(),
            || place(&image),
        )
        .then_some(fingerprint)
    }
}

fn place(image: &ImageData<'_>) -> bool {
    with_clipboard(|c| {
        c.set_image(ImageData {
            width: image.width,
            height: image.height,
            bytes: Cow::Borrowed(&image.bytes),
        })
    })
    .is_ok()
}

async fn while_current<T>(
    read: impl Future<Output = Option<T>>,
    changed: &mut watch::Receiver<()>,
    current: impl Fn() -> bool,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = changed.changed() => None,
        _ = async { while current() { tokio::time::sleep(POLL).await; } } => None,
        data = read => data,
    }
}

/// `RemoteOffer::image` 已经按编码大小筛过。复用文件流的额度、加密和中转限额，不占用控制 / 大块通道。
async fn read_png(file: &mut RemoteFile) -> Option<Vec<u8>> {
    let len = usize::try_from(file.size()).ok()?;
    if !(1..=MAX_CLIPBOARD_PNG).contains(&len) {
        return None;
    }
    let mut data = vec![0; len];
    let mut pos = 0;
    while pos < len {
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            file.read(&mut data[pos..]),
        )
        .await
        .ok()?
        .ok()?;
        if n == 0 {
            return None;
        }
        pos += n;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_pixels_dimensions_alpha_and_echo_hash() {
        let pixels = ImageData {
            width: 2,
            height: 1,
            bytes: Cow::Borrowed(&[1, 2, 3, 255, 9, 8, 7, 64]),
        };
        let Some(Clip::Image {
            png,
            pixel_hash: sent,
        }) = encode(&pixels)
        else {
            panic!()
        };
        let received = decode(&png).unwrap();
        assert_eq!((received.width, received.height), (2, 1));
        assert_eq!(received.bytes, pixels.bytes);
        assert_eq!(pixel_hash(&received), sent);
        let vertical = ImageData {
            width: 1,
            height: 2,
            bytes: pixels.bytes.clone(),
        };
        assert_ne!(pixel_hash(&vertical), sent);
        assert!(decode(&png[..png.len() / 2]).is_none());
    }

    #[tokio::test]
    async fn new_local_or_remote_copy_cancels_a_stalled_image() {
        use std::cell::Cell;
        for local in [false, true] {
            let (tx, mut changed) = watch::channel(());
            let current = Cell::new(true);
            let (start, started) = tokio::sync::oneshot::channel();
            let read = async {
                start.send(()).unwrap();
                std::future::pending::<Option<Vec<u8>>>().await
            };
            let cancel = async {
                started.await.unwrap();
                if local {
                    current.set(false);
                } else {
                    tx.send_replace(());
                }
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                tokio::join!(while_current(read, &mut changed, || current.get()), cancel)
            })
            .await
            .unwrap();
            assert!(result.is_none());
        }
    }

    #[test]
    #[ignore = "replaces the system clipboard; use an isolated desktop"]
    fn system_clipboard_roundtrips_a_bitmap() {
        let image = ImageData {
            width: 2,
            height: 1,
            bytes: Cow::Borrowed(&[25, 55, 70, 255, 0, 0, 0, 0]),
        };
        assert!(retry_write(|| true, || place(&image)));
        let Some(Clip::Image {
            png,
            pixel_hash: got,
        }) = super::super::read_clip().unwrap()
        else {
            panic!("expected a clipboard bitmap")
        };
        assert_eq!(got, pixel_hash(&image));
        assert_eq!(decode(&png).unwrap().bytes, image.bytes);
    }

    #[test]
    fn rejects_bad_dimensions_and_non_png() {
        assert!(rgba_len(0, 4).is_none());
        assert!(rgba_len(usize::MAX, 2).is_none());
        assert!(rgba_len(MAX_SIDE, MAX_SIDE).is_none());
        assert!(decode(b"not a PNG").is_none());
        assert!(
            encode(&ImageData {
                width: 2,
                height: 1,
                bytes: Cow::Borrowed(&[0; 4])
            })
            .is_none()
        );
    }

    /// 用指定颜色类型 / 位深编码一张小图，给 decode 喂非 RGBA8 的输入（截图常见 RGB / 调色板 / 16 位）。
    fn encode_raw(
        color: png::ColorType,
        depth: png::BitDepth,
        w: u32,
        h: u32,
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, w, h);
        encoder.set_color(color);
        encoder.set_depth(depth);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        png
    }

    #[test]
    fn decodes_rgb_to_rgba_with_opaque_alpha() {
        // 截图常见的 RGB 8 位：(10,20,30) (40,50,60) -> 补不透明 alpha
        let png = encode_raw(
            png::ColorType::Rgb,
            png::BitDepth::Eight,
            2,
            1,
            &[10, 20, 30, 40, 50, 60],
        );
        let img = decode(&png).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.bytes.as_ref(), &[10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn expands_grayscale_alpha_to_rgba() {
        // 灰度带 alpha：[g, a] -> [g, g, g, a]
        let png = encode_raw(
            png::ColorType::GrayscaleAlpha,
            png::BitDepth::Eight,
            2,
            1,
            &[10, 200, 30, 100],
        );
        let img = decode(&png).unwrap();
        assert_eq!(img.bytes.as_ref(), &[10, 10, 10, 200, 30, 30, 30, 100]);
    }

    #[test]
    fn strips_16bit_rgb_to_8bit_rgba() {
        // 16 位 RGB 取高字节，再补不透明 alpha
        let png = encode_raw(
            png::ColorType::Rgb,
            png::BitDepth::Sixteen,
            2,
            1,
            &[
                0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x11, 0x22, 0x33, 0x44,
            ],
        );
        let img = decode(&png).unwrap();
        assert_eq!(
            img.bytes.as_ref(),
            &[0x12, 0x56, 0x9a, 255, 0xde, 0x11, 0x33, 255]
        );
    }

    /// 造一项公告：路径只有一段（名称），和接收侧滤过的一样（见 `airhand_link` 的 `files::fetch::offered`）
    fn entry(name: &str, kind: FileKind, size: u64) -> FileEntry {
        FileEntry {
            path: vec![name.to_string()],
            kind,
            size,
            mtime: None,
            target: None,
        }
    }

    /// 预筛决定图片模式走解码还是走文件掉落，所以名字、大小、类型的边界都要卡住
    #[test]
    fn png_pre_filter_accepts_only_png_files() {
        // 名字：.png 不分大小写；别的扩展名、没有扩展名、多重扩展名都不算
        assert!(looks_like_png_file(&entry("a.png", FileKind::File, 10)));
        assert!(looks_like_png_file(&entry("A.PNG", FileKind::File, 10)));
        assert!(looks_like_png_file(&entry("截图.PnG", FileKind::File, 10)));
        assert!(!looks_like_png_file(&entry("a.jpg", FileKind::File, 10)));
        assert!(!looks_like_png_file(&entry("a.txt", FileKind::File, 10)));
        assert!(!looks_like_png_file(&entry("a", FileKind::File, 10)));
        assert!(!looks_like_png_file(&entry(".png", FileKind::File, 10)));
        assert!(!looks_like_png_file(&entry(
            "a.png.exe",
            FileKind::File,
            10
        )));
        assert!(!looks_like_png_file(&entry(
            "a.png.tar",
            FileKind::File,
            10
        )));
        // 大小：0 和超过上限都不要，正好等于上限要
        assert!(!looks_like_png_file(&entry("a.png", FileKind::File, 0)));
        assert!(looks_like_png_file(&entry(
            "a.png",
            FileKind::File,
            MAX_CLIPBOARD_PNG as u64
        )));
        assert!(!looks_like_png_file(&entry(
            "a.png",
            FileKind::File,
            MAX_CLIPBOARD_PNG as u64 + 1
        )));
        // 只有文件算：目录、链接即使名字像也不要
        assert!(!looks_like_png_file(&entry("a.png", FileKind::Dir, 10)));
        assert!(!looks_like_png_file(&entry("a.png", FileKind::Link, 10)));
        // 空路径：名称取不到就是空串，不 panic（接收侧本来也滤掉了路径为空的一项）
        assert!(!looks_like_png_file(&FileEntry {
            path: vec![],
            kind: FileKind::File,
            size: 10,
            mtime: None,
            target: None
        }));
    }
}
