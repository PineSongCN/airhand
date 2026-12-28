//! 控制台的"我的设备"：连接过的电脑，保存在 config.toml 的 `[[device]]` 里（和控制码等设置在同一个文件，见 [`crate::config`]）。
//!
//! ```toml
//! [[device]]
//! code = "482913"
//! name = "DESIGN-WS"
//! alias = "设计部"
//! os = "Windows 11 Pro"
//! last_used = 2026-11-08T10:20:30Z
//! quality = { fps = 30, bitrate_kbps = 4000, max_short = 1080, adaptive = true, codec = "h264" }
//! mouse = "game"
//! auto_privacy = true
//! auto_host_mute = true
//! view_style = { mode = "native", percent = 150 }
//! virtual_display = { width = 2560, height = 1440, follow = false, scale = 125 }
//! virtual_layout = [{ width = 2560, height = 1440, follow = false, scale = 125, position = "right" }]
//! resume = "q83vEjRWeJCrze8SNFZ4kA=="
//! host_key = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
//! ```
//!
//! `mouse` 是上次用的鼠标模式（控制台的"桌面" / "游戏"，没有就是"自动"）。
//! `modifier_map` 是按这台电脑记住的修饰键映射：本机的修饰键（`ctrl` / `alt` / `meta` / `shift`）→
//! 发给对方的修饰键，没列出的原样发送（见控制台的 `lib/modifier-map.ts`）。旧版本只有一个
//! `swap_ctrl_command = true`（操作 Mac 时互换 Ctrl 和 Command）：读到它时换成 `{ ctrl = "meta", meta = "ctrl" }`，
//! 而写的时候两种都写，退回到旧版本也还能用。
//!
//! `host_key` 是那台电脑的端到端加密公钥（第一次连上时记下，见 `airhand_link::controller` 的"端到端加密"）：
//! 之后只认它，对不上就警告。是公钥，不用加密。
//!
//! 控制码能直接控制那台电脑，相当于钥匙：
//! * Windows：config.toml 在安装目录里，本机的所有账户都能读，所以 `code` 用**当前用户**的 DPAPI 加密，
//!   别的账户、别的电脑都解不开。解不开的（别的账户保存的）原样保留，不显示；
//! * macOS / Linux：文件在用户自己的目录里，权限 600（见 [`crate::config`]），`code` 直接写 6 位数字。
//!
//! 手动添加时 `code` 写 6 位数字在所有平台上都可以。
//!
//! 每台设备的解锁设置（Windows 被控端的锁屏，见 `host::unlock`）存在 `[[device_unlock]]` 里，
//! 和 `[[device]]` 分开：`[[device]]` 是整个列表换来换去的（存设备时重写），凭据混在里面容易被整列表覆盖掉。
//! 密码和 PIN 同样用当前用户的 DPAPI 加密（见 [`crate::config::secret`]），解不开的（别的账户保存的）
//! 原样保留、不显示（见 [`merge_unlock`]）。

use airhand_proto::handshake::ExtensionPosition;
use airhand_proto::session::{
    Codec, QualitySettings, UnlockMethod, VirtualDisplaySettings, VirtualMonitor,
    valid_virtual_layout, MAX_UNLOCK_CRED,
};
use airhand_proto::signal::ResumeToken;
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crate::config::UnlockMethodPref;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use toml_edit::{Datetime, InlineTable, Item, Table, Value};
use tracing::warn;

/// 每个账户最多保存多少台（控制台也按这个数截断）
pub const MAX: usize = 50;
/// 文件里最多多少项（含 Windows 上别的账户保存的）
pub const MAX_IN_FILE: usize = 200;
/// 名称等文字的长度上限（字符）
const MAX_TEXT: usize = 200;
/// 加密后的 `code` 的长度上限
const MAX_CODE: usize = 1024;
/// 密码 / PIN 的长度上限（字符，和解锁协议一致）
const MAX_CRED: usize = MAX_UNLOCK_CRED;

/// 一台设备。和控制台之间是 JSON（camelCase）；`code` 在内存里是 6 位数字，写进文件之前才加密（[`seal`]）
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    /// 控制码、重连凭证和主机公钥只属于这个中转服务器。旧记录属于主服务器。
    #[serde(default)]
    pub server: String,
    pub code: String,
    /// 用户起的名字（为空时显示对方的设备名）
    #[serde(default)]
    pub alias: Option<String>,
    /// 对方的设备名
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub os: String,
    /// 重连凭证：对方不在线时等它上线，不算猜码
    #[serde(default)]
    pub resume: Option<ResumeToken>,
    /// 对方的端到端加密公钥（64 位十六进制）
    #[serde(default)]
    pub host_key: Option<String>,
    /// 最后一次连接的时间（Unix 毫秒）
    #[serde(default)]
    pub last_used: i64,
    /// 上次用的画质
    #[serde(default)]
    pub quality: Option<QualitySettings>,
    /// 上次用的鼠标模式："desktop" / "game"，`None` 是自动（不认识的也当自动，见 [`mouse_mode`]）
    #[serde(default)]
    pub mouse: Option<String>,
    /// 修饰键映射：本机的修饰键 → 发给对方的（没写的就是原样发送）
    #[serde(default)]
    pub modifier_map: BTreeMap<String, String>,
    /// 新建远程桌面时请求防窥，不保存会话中临时切换的状态。
    #[serde(default)]
    pub auto_privacy: bool,
    /// 新建远程桌面时请求静音对方的默认输出，与本机播放无关。
    #[serde(default)]
    pub auto_host_mute: bool,
    #[serde(default)]
    pub view_style: Option<ViewStyle>,
    /// 普通桌面的虚拟屏请求。Windows 读回的实际值、扩展屏的握手尺寸都不保存在这里。
    #[serde(default)]
    pub virtual_display: Option<VirtualDisplaySettings>,
    /// 已经摆到桌面上的那几块虚拟屏，一块一份设置。与上面那条是两回事：上面是「想要一块什么样的」，
    /// 这里是「实际摆成什么样了」，重连时照着重放（见 `client/src/lib/session.ts`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub virtual_layout: Vec<VirtualMonitor>,
}

/// 本地显示方式，默认的适应窗口不写。固定倍率只接受显示方式菜单中的档位。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ViewStyle {
    LocalFit,
    Native { percent: u16 },
}

impl ViewStyle {
    fn valid(&self) -> bool {
        match self {
            Self::LocalFit => true,
            Self::Native { percent } => {
                matches!(percent, 50 | 75 | 100 | 150 | 200 | 250 | 300 | 350 | 400)
            }
        }
    }
}

fn custom_display(settings: &VirtualDisplaySettings) -> bool {
    settings.valid() && *settings != VirtualDisplaySettings::default()
}

/// 旧的"互换 Ctrl 和 ⌘ Command"
fn swap_ctrl_command() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("ctrl".to_string(), "meta".to_string()),
        ("meta".to_string(), "ctrl".to_string()),
    ])
}

fn is_modifier_kind(k: &str) -> bool {
    matches!(k, "ctrl" | "alt" | "meta" | "shift")
}

/// 去掉不认识的、没变的，只留下真的映射
fn clean_modifier_map(map: BTreeMap<String, String>) -> BTreeMap<String, String> {
    map.into_iter()
        .filter(|(from, to)| is_modifier_kind(from) && is_modifier_kind(to) && from != to)
        .collect()
}

/// 认识的鼠标模式（自动是默认，不记）
fn mouse_mode(s: &str) -> Option<&'static str> {
    match s.trim() {
        "desktop" => Some("desktop"),
        "game" => Some("game"),
        _ => None,
    }
}

/// 6 位数字、不以 0 开头（与 airhand_proto::parse_code 相同）
pub fn valid_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) && !code.starts_with('0')
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_TEXT).collect()
}

/// 整理控制台发来的列表：去掉无效的、重复的，按最后连接时间排序，最多 [`MAX`] 台
pub fn normalize(mut list: Vec<Device>) -> Vec<Device> {
    list.retain(|d| valid_code(&d.code));
    list.sort_by_key(|d| std::cmp::Reverse(d.last_used));
    let mut seen = std::collections::HashSet::new();
    list.retain(|d| seen.insert((d.server.clone(), d.code.clone())));
    list.truncate(MAX);
    for d in &mut list {
        d.name = clip(&d.name);
        d.os = clip(&d.os);
        d.alias = d.alias.as_deref().map(clip).filter(|a| !a.is_empty());
        d.host_key = d.host_key.as_deref().and_then(host_key);
        d.mouse = d.mouse.as_deref().and_then(mouse_mode).map(Into::into);
        d.modifier_map = clean_modifier_map(std::mem::take(&mut d.modifier_map));
        d.view_style = d.view_style.filter(ViewStyle::valid);
        d.virtual_display = d.virtual_display.filter(custom_display);
        if !valid_virtual_layout(&d.virtual_layout) {
            d.virtual_layout.clear();
        }
    }
    list
}

/// 64 位十六进制的公钥（小写）；不像样的不要
fn host_key(s: &str) -> Option<String> {
    let k = s.trim().to_ascii_lowercase();
    airhand_link::secure::unhex32(&k).map(|_| k)
}

// ───────────────────────────── 读 ─────────────────────────────

/// 配置文件里本账户的设备（文件不存在、没有设备时为空）
pub fn load() -> Vec<Device> {
    let Some(text) = crate::config::read_text() else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        warn!("config.toml isn't valid TOML, can't read the saved devices");
        return Vec::new();
    };
    let mut list = Vec::new();
    for d in entries(&doc) {
        match open(d.clone()) {
            Some(dev) => list.push(dev),
            // 别的账户保存的（解不开）或者坏了：不显示，保存时原样留在文件里（见 for_file）。
            // 记下是哪台：排查"历史不见了"时要分清"从来没记过"和"记过但这个账户解不开"
            None => warn!(
                server = %d.server,
                name = %d.name,
                "a saved device can't be opened: its code isn't for this account, or the entry is corrupted"
            ),
        }
    }
    let primary = crate::config::configured_server(&doc);
    for d in &mut list {
        if d.server.is_empty() {
            d.server = primary.to_owned();
        }
    }
    normalize(list)
}

/// 文件里的所有项（`code` 还没解密）
pub fn entries(doc: &toml_edit::DocumentMut) -> Vec<Device> {
    let Some(arr) = doc.get("device").and_then(Item::as_array_of_tables) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(from_table)
        .take(MAX_IN_FILE)
        .collect()
}

fn from_table(t: &Table) -> Option<Device> {
    let str_of = |k: &str| {
        t.get(k)
            .and_then(Item::as_str)
            .map(clip)
            .unwrap_or_default()
    };
    let code = t.get("code")?.as_str()?.trim().to_string();
    if code.is_empty() || code.len() > MAX_CODE {
        return None;
    }
    let alias = str_of("alias");
    Some(Device {
        server: match t.get("server") {
            Some(item) => item.as_str()?.trim().to_owned(),
            None => String::new(),
        },
        code,
        alias: (!alias.is_empty()).then_some(alias),
        name: str_of("name"),
        os: str_of("os"),
        resume: t
            .get("resume")
            .and_then(Item::as_str)
            .and_then(|s| STANDARD.decode(s.trim()).ok())
            .and_then(|b| ResumeToken::try_from(b.as_slice()).ok()),
        last_used: match t.get("last_used") {
            Some(Item::Value(Value::Datetime(d))) => to_millis(d.value()).unwrap_or(0),
            Some(Item::Value(Value::Integer(i))) => *i.value(),
            _ => 0,
        },
        quality: t.get("quality").and_then(quality_from),
        mouse: t
            .get("mouse")
            .and_then(Item::as_str)
            .and_then(mouse_mode)
            .map(Into::into),
        modifier_map: modifier_map_from(t),
        auto_privacy: t.get("auto_privacy").and_then(Item::as_bool) == Some(true),
        auto_host_mute: t.get("auto_host_mute").and_then(Item::as_bool) == Some(true),
        view_style: t.get("view_style").and_then(view_style_from),
        virtual_display: t.get("virtual_display").and_then(virtual_display_from),
        virtual_layout: t
            .get("virtual_layout")
            .and_then(layout_from)
            .unwrap_or_default(),
        host_key: t.get("host_key").and_then(Item::as_str).and_then(host_key),
    })
}

/// 文件里的修饰键映射。新版本写 `modifier_map = { alt = "meta" }`；只有旧版本写的
/// `swap_ctrl_command = true` 时，换成"互换 Ctrl 和 ⌘"
fn modifier_map_from(t: &Table) -> BTreeMap<String, String> {
    if let Some(it) = t.get("modifier_map").and_then(Item::as_table_like) {
        return clean_modifier_map(
            it.iter()
                .filter_map(|(k, v)| Some((k.to_owned(), v.as_str()?.to_owned())))
                .collect(),
        );
    }
    if t.get("swap_ctrl_command").and_then(Item::as_bool) == Some(true) {
        return swap_ctrl_command();
    }
    BTreeMap::new()
}

fn view_style_from(item: &Item) -> Option<ViewStyle> {
    let t = item.as_table_like()?;
    match t.get("mode")?.as_str()? {
        "localFit" => Some(ViewStyle::LocalFit),
        "native" => Some(ViewStyle::Native {
            percent: u16::try_from(t.get("percent")?.as_integer()?).ok()?,
        })
        .filter(ViewStyle::valid),
        _ => None,
    }
}

fn layout_from(item: &Item) -> Option<Vec<VirtualMonitor>> {
    let list = item.as_array()?;
    if list.len() > airhand_proto::MAX_STREAMS as usize {
        return None;
    }
    let monitors = list
        .iter()
        .map(|v| {
            let t = v.as_inline_table()?;
            let position = match t.get("position")?.as_str()? {
                "right" => ExtensionPosition::Right,
                "left" => ExtensionPosition::Left,
                "above" => ExtensionPosition::Above,
                "below" => ExtensionPosition::Below,
                _ => return None,
            };
            Some(VirtualMonitor {
                settings: display_settings(t)?,
                position,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    valid_virtual_layout(&monitors).then_some(monitors)
}

fn virtual_display_from(item: &Item) -> Option<VirtualDisplaySettings> {
    display_settings(item.as_table_like()?)
}

fn display_settings(t: &dyn toml_edit::TableLike) -> Option<VirtualDisplaySettings> {
    Some(VirtualDisplaySettings {
        width: u32::try_from(t.get("width")?.as_integer()?).ok()?,
        height: u32::try_from(t.get("height")?.as_integer()?).ok()?,
        follow: t.get("follow")?.as_bool()?,
        scale: u16::try_from(t.get("scale")?.as_integer()?).ok()?,
    })
    .filter(custom_display)
}

fn quality_from(item: &Item) -> Option<QualitySettings> {
    let t = item.as_table_like()?;
    let int = |k: &str| t.get(k).and_then(Item::as_integer);
    // 和界面的 JSON 一样的名字（"h264"）；之前的版本写的是 "H264"，也认
    let name = t.get("codec")?.as_str()?;
    let codec = Codec::from_name(name).or_else(|| Codec::from_name(&name.to_ascii_lowercase()))?;
    Some(QualitySettings {
        fps: u8::try_from(int("fps")?)
            .ok()
            .filter(|f| (1..=120).contains(f))?,
        bitrate_kbps: u32::try_from(int("bitrate_kbps")?).ok()?,
        max_short: u16::try_from(int("max_short")?).ok()?,
        adaptive: t.get("adaptive").and_then(Item::as_bool)?,
        codec,
        // 画不画光标跟着鼠标模式走（上面的 `mouse`），不算画质
        draw_cursor: false,
        video_paused: false,
        riv_video_mask: 0,
    })
}

/// 解开 `code`：6 位数字原样使用（macOS / Linux，或者手动添加的）；Windows 上其余的按 DPAPI 解密。
/// 解不开（别的账户保存的、坏了的）返回 `None`
fn open(mut d: Device) -> Option<Device> {
    if !valid_code(&d.code) {
        d.code = crate::config::secret::open_device_code(&d.code).ok()?;
        if !valid_code(&d.code) {
            return None;
        }
    }
    Some(d)
}

// ───────────────────────────── 写 ─────────────────────────────

/// 准备写进文件的完整列表：本账户的设备（`code` 加密后），Windows 上再加上文件里别的账户的设备（原样）
pub fn for_file(mine: Vec<Device>) -> Result<Vec<Device>> {
    let mine = normalize(mine);
    let mut out = Vec::with_capacity(mine.len());
    for d in &mine {
        out.push(seal(d.clone())?);
    }
    // 别的账户保存的（本账户解不开）原样保留；本账户的以控制台发来的为准（删掉的就不要了）
    #[cfg(windows)]
    if let Some(doc) =
        crate::config::read_text().and_then(|t| t.parse::<toml_edit::DocumentMut>().ok())
    {
        let kept: Vec<_> = entries(&doc)
            .into_iter()
            .filter(|e| open(e.clone()).is_none())
            .collect();
        if !kept.is_empty() {
            // 这些项控制台里看不到（解不开），但留在文件里；记个数，排查时对得上账
            tracing::info!(kept = kept.len(), "keeping device entries this account can't open");
        }
        out.extend(kept);
    }
    let before = out.len();
    out.truncate(MAX_IN_FILE);
    if before > out.len() {
        warn!(before, limit = MAX_IN_FILE, "too many device entries, the list was cut short");
    }
    Ok(out)
}

fn seal(mut d: Device) -> Result<Device> {
    d.code = crate::config::secret::seal_device_code(&d.code)?;
    Ok(d)
}

/// 写进 config.toml 的一项。文字太长、`code` 不像样的直接丢掉（Windows 上这份列表来自命名管道，要再检查一遍）
pub fn to_table(d: &Device) -> Option<Table> {
    let code = d.code.trim();
    if code.is_empty() || code.len() > MAX_CODE || code.contains(['\n', '\r']) {
        return None;
    }
    let mut t = Table::new();
    if !d.server.is_empty() {
        if d.server.len() > 512 || d.server.chars().any(char::is_control) {
            return None;
        }
        t["server"] = toml_edit::value(&d.server);
    }
    t["code"] = toml_edit::value(code);
    t["name"] = toml_edit::value(clip(&d.name));
    if let Some(a) = d.alias.as_deref().map(clip).filter(|a| !a.is_empty()) {
        t["alias"] = toml_edit::value(a);
    }
    if !d.os.trim().is_empty() {
        t["os"] = toml_edit::value(clip(&d.os));
    }
    if let Some(dt) = from_millis(d.last_used) {
        t["last_used"] = toml_edit::value(dt);
    }
    if let Some(q) = &d.quality {
        let mut it = InlineTable::new();
        it.insert("fps", i64::from(q.fps).into());
        it.insert("bitrate_kbps", i64::from(q.bitrate_kbps).into());
        it.insert("max_short", i64::from(q.max_short).into());
        it.insert("adaptive", q.adaptive.into());
        it.insert("codec", q.codec.or_h264().name().unwrap_or("h264").into());
        t["quality"] = toml_edit::value(it);
    }
    if let Some(m) = d.mouse.as_deref().and_then(mouse_mode) {
        t["mouse"] = toml_edit::value(m);
    }
    let map = clean_modifier_map(d.modifier_map.clone());
    if !map.is_empty() {
        let mut it = InlineTable::new();
        for (from, to) in &map {
            it.insert(from, to.clone().into());
        }
        t["modifier_map"] = toml_edit::value(it);
        // 退回到旧版本（只认这个开关）时也还是原来的行为
        if map == swap_ctrl_command() {
            t["swap_ctrl_command"] = toml_edit::value(true);
        }
    }
    if d.auto_privacy {
        t["auto_privacy"] = toml_edit::value(true);
    }
    if d.auto_host_mute {
        t["auto_host_mute"] = toml_edit::value(true);
    }
    if let Some(style) = d.view_style.filter(ViewStyle::valid) {
        let mut it = InlineTable::new();
        match style {
            ViewStyle::LocalFit => {
                it.insert("mode", "localFit".into());
            }
            ViewStyle::Native { percent } => {
                it.insert("mode", "native".into());
                it.insert("percent", i64::from(percent).into());
            }
        }
        t["view_style"] = toml_edit::value(it);
    }
    let display_table = |s: VirtualDisplaySettings| {
        let mut it = InlineTable::new();
        it.insert("width", i64::from(s.width).into());
        it.insert("height", i64::from(s.height).into());
        it.insert("follow", s.follow.into());
        it.insert("scale", i64::from(s.scale).into());
        it
    };
    if let Some(s) = d.virtual_display.filter(custom_display) {
        t["virtual_display"] = toml_edit::value(display_table(s));
    }
    if !d.virtual_layout.is_empty() && valid_virtual_layout(&d.virtual_layout) {
        let mut list = toml_edit::Array::new();
        for monitor in &d.virtual_layout {
            let mut it = display_table(monitor.settings);
            let side = match monitor.position {
                ExtensionPosition::Right => "right",
                ExtensionPosition::Left => "left",
                ExtensionPosition::Above => "above",
                ExtensionPosition::Below => "below",
            };
            it.insert("position", side.into());
            list.push(it);
        }
        t["virtual_layout"] = toml_edit::value(list);
    }
    if let Some(r) = &d.resume {
        t["resume"] = toml_edit::value(STANDARD.encode(r));
    }
    if let Some(k) = d.host_key.as_deref().and_then(host_key) {
        t["host_key"] = toml_edit::value(k);
    }
    Some(t)
}

// ───────────────────────────── 解锁设置（控制端，[[device_unlock]]） ─────────────────────────────

/// 一台设备的解锁设置（控制端这边存的，用于 Windows 被控端的锁屏，见 `host::unlock`）。
/// 内存里密码和 PIN 是明文：写进文件之前才加密（[`seal_unlock`]，Windows 用当前用户的 DPAPI），
/// 发给被控端时随解锁请求走端到端加密的会话（[`UnlockCreds`]），界面拿到后只用、不存
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUnlock {
    /// 这台设备属于哪个中转服务器，空是本机配置的主服务器（同 [`Device`]）
    #[serde(default)]
    pub server: String,
    /// 控制码（6 位数字）
    pub code: String,
    /// 先试哪种凭据
    #[serde(default)]
    pub method: UnlockMethodPref,
    /// 控制端连上、发现锁屏时自动试一次解锁（关了就要手动点"解锁"）
    #[serde(default)]
    pub auto: bool,
    /// Windows 账户密码
    #[serde(default)]
    pub password: Option<String>,
    /// PIN
    #[serde(default)]
    pub pin: Option<String>,
}

/// 给界面看的：只说存没存凭据，不带凭据本身
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceUnlockView {
    pub server: String,
    pub code: String,
    pub method: UnlockMethodPref,
    pub auto: bool,
    pub has_password: bool,
    pub has_pin: bool,
}

/// 界面发来的一项保存请求（改一台设备的解锁设置）：`password` / `pin`
/// `None` 保持存了的、`Some("")` 去掉存的、`Some(text)` 换成它（明文，写文件前加密）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockItem {
    pub server: String,
    pub code: String,
    pub method: UnlockMethodPref,
    pub auto: bool,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub pin: Option<String>,
}

/// 解锁一台设备要用的凭据（发解锁请求前按需取，界面只用、不存）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlockCreds {
    pub auto: bool,
    /// 试的先后（只列真的存了的凭据）
    pub order: Vec<UnlockMethod>,
    pub password: Option<String>,
    pub pin: Option<String>,
}

impl DeviceUnlock {
    /// 试凭据的先后：只存了一种时就是那一种；都存了按偏好的顺序（`Auto` 先密码，`PinFirst` 先 PIN）
    pub fn order(&self) -> Vec<UnlockMethod> {
        use UnlockMethod::{Password, Pin};
        let has_pw = self.password.as_deref().is_some_and(|p| !p.trim().is_empty());
        let has_pin = self.pin.as_deref().is_some_and(|p| !p.trim().is_empty());
        match self.method {
            UnlockMethodPref::PasswordOnly => has_pw.then_some(Password).into_iter().collect(),
            UnlockMethodPref::PinOnly => has_pin.then_some(Pin).into_iter().collect(),
            UnlockMethodPref::PinFirst => {
                let mut v = Vec::with_capacity(2);
                if has_pin {
                    v.push(Pin);
                }
                if has_pw {
                    v.push(Password);
                }
                v
            }
            UnlockMethodPref::Auto => {
                let mut v = Vec::with_capacity(2);
                if has_pw {
                    v.push(Password);
                }
                if has_pin {
                    v.push(Pin);
                }
                v
            }
        }
    }

    /// 界面里显示的样子（不含凭据本身）
    pub fn view(&self) -> DeviceUnlockView {
        DeviceUnlockView {
            server: self.server.clone(),
            code: self.code.clone(),
            method: self.method,
            auto: self.auto,
            has_password: self.password.as_deref().is_some_and(|p| !p.trim().is_empty()),
            has_pin: self.pin.as_deref().is_some_and(|p| !p.trim().is_empty()),
        }
    }

    /// 发解锁请求要用的凭据（明文的只用这一次）
    pub fn creds(&self) -> UnlockCreds {
        UnlockCreds {
            auto: self.auto,
            order: self.order(),
            password: self.password.clone().filter(|p| !p.trim().is_empty()),
            pin: self.pin.clone().filter(|p| !p.trim().is_empty()),
        }
    }
}

/// 配置文件里 `[[device_unlock]]` 的一项：`code`、`password`、`pin` 都是加密后的字符串。
/// 服务模式里由控制台加密后经命名管道发给服务里的被控端，服务原样写进 config.toml
/// （[`crate::config::save_device_unlock`]）
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UnlockEntry {
    #[serde(default)]
    pub server: String,
    pub code: String,
    /// [`UnlockMethodPref::code`]（"auto" / "pinFirst" / …）
    pub method: String,
    #[serde(default)]
    pub auto: bool,
    pub password: Option<String>,
    pub pin: Option<String>,
}

impl UnlockEntry {
    /// 解开 `code`、密码和 PIN。解不开（别的账户保存的、坏了的）返回 `None`：不显示，
    /// 保存时原样留在文件里（见 [`merge_unlock`]）
    fn open(self) -> Option<DeviceUnlock> {
        let mut code = self.code;
        if !valid_code(&code) {
            code = crate::config::secret::open_device_code(&code).ok()?;
            if !valid_code(&code) {
                return None;
            }
        }
        let password = match self.password.as_deref() {
            Some(p) => Some(open_text(p).ok()?),
            None => None,
        };
        let pin = match self.pin.as_deref() {
            Some(p) => Some(open_text(p).ok()?),
            None => None,
        };
        Some(DeviceUnlock {
            server: self.server,
            code,
            method: UnlockMethodPref::from_code(&self.method).unwrap_or_default(),
            auto: self.auto,
            password,
            pin,
        })
    }
}

fn open_text(s: &str) -> Result<String> {
    Ok(String::from_utf8(crate::config::secret::open_bytes(
        s,
        crate::config::secret::Kind::Unlock,
    )?)?)
}

/// 配置文件里本账户的解锁设置（文件不存在、没有设置时为空）
pub fn load_unlock() -> Vec<DeviceUnlock> {
    let Some(text) = crate::config::read_text() else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        warn!("config.toml isn't valid TOML, can't read the saved unlock settings");
        return Vec::new();
    };
    let mut list = Vec::new();
    for e in unlock_entries(&doc) {
        match e.clone().open() {
            Some(mut u) => {
                if u.server.is_empty() {
                    u.server = crate::config::configured_server(&doc).to_owned();
                }
                list.push(u);
            }
            None => warn!(
                server = %e.server,
                "a saved unlock entry can't be opened: its credentials aren't for this account, or the entry is corrupted"
            ),
        }
    }
    normalize_unlock(list)
}

/// 文件里的所有解锁设置项（`code`、`password`、`pin` 还没解密）
fn unlock_entries(doc: &toml_edit::DocumentMut) -> Vec<UnlockEntry> {
    let Some(arr) = doc.get("device_unlock").and_then(Item::as_array_of_tables) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(unlock_from_table)
        .take(MAX_IN_FILE)
        .collect()
}

fn unlock_from_table(t: &Table) -> Option<UnlockEntry> {
    let sealed = |k: &str| {
        t.get(k)
            .and_then(Item::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_CODE && !s.contains(['\n', '\r']))
            .map(str::to_string)
    };
    let code = t.get("code")?.as_str()?.trim().to_string();
    if code.is_empty() || code.len() > MAX_CODE {
        return None;
    }
    Some(UnlockEntry {
        server: match t.get("server") {
            Some(item) => item.as_str()?.trim().to_owned(),
            None => String::new(),
        },
        code,
        method: t
            .get("method")
            .and_then(Item::as_str)
            .unwrap_or("auto")
            .trim()
            .to_string(),
        auto: t.get("auto").and_then(Item::as_bool) == Some(true),
        password: sealed("password"),
        pin: sealed("pin"),
    })
}

/// 整理解锁设置：去掉 `code` 不像样的、重复的，最多 [`MAX`] 台；密码和 PIN 截到协议上限
fn normalize_unlock(mut list: Vec<DeviceUnlock>) -> Vec<DeviceUnlock> {
    list.retain(|u| valid_code(&u.code));
    let mut seen = std::collections::HashSet::new();
    list.retain(|u| seen.insert((u.server.clone(), u.code.clone())));
    list.truncate(MAX);
    for u in &mut list {
        u.password = u
            .password
            .as_deref()
            .map(|p| p.trim().chars().take(MAX_CRED).collect::<String>())
            .filter(|p| !p.is_empty());
        u.pin = u
            .pin
            .as_deref()
            .map(|p| p.trim().chars().take(MAX_CRED).collect::<String>())
            .filter(|p| !p.is_empty());
    }
    list
}

/// 解锁一台设备要用的凭据（界面发解锁请求前按需取）。没存过、解不开：`None`
pub fn unlock_creds(server: &str, code: &str) -> Option<UnlockCreds> {
    let code = code.trim();
    let server = server.trim();
    load_unlock()
        .into_iter()
        .find(|u| u.code == code && (server.is_empty() || u.server == server))
        .map(|u| u.creds())
}

/// 准备写进文件的完整列表：界面发来的项合并进本账户现有的解锁设置（`code`、密码和 PIN 加密后），
/// 没动过的保持原样（重新加密），Windows 上文件里别的账户的（解不开的）原样保留
pub fn merge_unlock(items: &[UnlockItem]) -> Result<Vec<UnlockEntry>> {
    let doc = crate::config::read_text().and_then(|t| t.parse::<toml_edit::DocumentMut>().ok());
    let primary = doc
        .as_ref()
        .map(|d| crate::config::configured_server(d).to_owned())
        .unwrap_or_default();
    // 文件里本账户解得开的（合并界面发来的）和解不开的（原样保留）
    let mut mine: BTreeMap<(String, String), DeviceUnlock> = BTreeMap::new();
    let mut raw = Vec::new();
    if let Some(doc) = &doc {
        for e in unlock_entries(doc) {
            let server = if e.server.is_empty() {
                primary.clone()
            } else {
                e.server.clone()
            };
            match e.clone().open() {
                Some(mut u) => {
                    u.server = server;
                    mine.insert((u.server.clone(), u.code.clone()), u);
                }
                None => raw.push(e),
            }
        }
    }
    let mut out: Vec<UnlockEntry> = Vec::with_capacity(mine.len() + items.len());
    for item in items {
        let code = item.code.trim().to_string();
        if !valid_code(&code) {
            continue; // code 不像样：这项不要
        }
        let server = if item.server.trim().is_empty() {
            primary.clone()
        } else {
            clip(&item.server)
        };
        let mut u = mine.remove(&(server.clone(), code.clone())).unwrap_or(DeviceUnlock {
            server: String::new(),
            code: String::new(),
            method: item.method,
            auto: item.auto,
            password: None,
            pin: None,
        });
        u.server = server;
        u.code = code;
        u.method = item.method;
        u.auto = item.auto;
        // None 保持存了的；空字符串去掉；非空的换上（截到协议上限）
        let cred = |v: Option<&str>, old: Option<String>| {
            match v {
                None => old.filter(|s| !s.trim().is_empty()),
                Some(s) => {
                    let s = s.trim().chars().take(MAX_CRED).collect::<String>();
                    (!s.is_empty()).then_some(s)
                }
            }
        };
        u.password = cred(item.password.as_deref(), u.password.take());
        u.pin = cred(item.pin.as_deref(), u.pin.take());
        out.push(seal_unlock(&u)?);
    }
    // 界面没动过的：保持原样（重新加密）；别的账户的解不开，原样保留
    for (_, u) in mine {
        out.push(seal_unlock(&u)?);
    }
    if !raw.is_empty() {
        tracing::info!(kept = raw.len(), "keeping unlock entries this account can't open");
        out.extend(raw);
    }
    let before = out.len();
    out.truncate(MAX_IN_FILE);
    if before > out.len() {
        warn!(before, limit = MAX_IN_FILE, "too many unlock entries, the list was cut short");
    }
    Ok(out)
}

/// 加密 `code`、密码和 PIN，写进文件之前的样子
fn seal_unlock(u: &DeviceUnlock) -> Result<UnlockEntry> {
    let seal = |v: &Option<String>| -> Result<Option<String>> {
        match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Ok(Some(crate::config::secret::seal_bytes(
                s.as_bytes(),
                crate::config::secret::Kind::Unlock,
            )?)),
            None => Ok(None),
        }
    };
    Ok(UnlockEntry {
        server: u.server.clone(),
        code: crate::config::secret::seal_device_code(&u.code)?,
        method: u.method.code().to_string(),
        auto: u.auto,
        password: seal(&u.password)?,
        pin: seal(&u.pin)?,
    })
}

/// 写进 config.toml 的一项。文字太长、`code` 不像样的直接丢掉（服务模式里这份列表来自命名管道，要再检查一遍）
pub fn unlock_to_table(e: &UnlockEntry) -> Option<Table> {
    let code = e.code.trim();
    if code.is_empty() || code.len() > MAX_CODE || code.contains(['\n', '\r']) {
        return None;
    }
    let mut t = Table::new();
    if !e.server.is_empty() {
        if e.server.len() > 512 || e.server.chars().any(char::is_control) {
            return None;
        }
        t["server"] = toml_edit::value(&e.server);
    }
    t["code"] = toml_edit::value(code);
    let method = UnlockMethodPref::from_code(&e.method).unwrap_or_default();
    if method != UnlockMethodPref::default() {
        t["method"] = toml_edit::value(method.code());
    }
    if e.auto {
        t["auto"] = toml_edit::value(true);
    }
    let sealed_ok = |s: Option<&str>| s.is_some_and(|s| !s.is_empty() && s.len() <= MAX_CODE);
    if sealed_ok(e.password.as_deref()) {
        t["password"] = toml_edit::value(e.password.as_deref().unwrap());
    }
    if sealed_ok(e.pin.as_deref()) {
        t["pin"] = toml_edit::value(e.pin.as_deref().unwrap());
    }
    Some(t)
}

// ───────────────────────────── 时间 ─────────────────────────────
// last_used 写成 TOML 的日期时间（UTC），人也看得懂。不为这点功能引入日期库：公历换算用的是
// Howard Hinnant 的 days_from_civil / civil_from_days

pub(crate) fn to_millis(d: &Datetime) -> Option<i64> {
    let date = d.date?;
    let (y, m, day) = (
        i64::from(date.year),
        i64::from(date.month),
        i64::from(date.day),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let (h, min, s) = d.time.map_or((0, 0, 0), |t| {
        (
            i64::from(t.hour),
            i64::from(t.minute),
            i64::from(t.second.unwrap_or(0)),
        )
    });
    let offset_min = match d.offset {
        Some(toml_edit::Offset::Custom { minutes }) => i64::from(minutes),
        _ => 0,
    };
    Some(((days * 24 + h) * 60 + min - offset_min) * 60_000 + s * 1000)
}

pub(crate) fn from_millis(ms: i64) -> Option<Datetime> {
    if ms <= 0 {
        return None;
    }
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(Datetime {
        date: Some(toml_edit::Date {
            year: u16::try_from(year).ok()?,
            month: month as u8,
            day: day as u8,
        }),
        time: Some(toml_edit::Time {
            hour: (rem / 3600) as u8,
            minute: (rem / 60 % 60) as u8,
            second: Some((rem % 60) as u8),
            nanosecond: None,
        }),
        offset: Some(toml_edit::Offset::Z),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(code: &str, last_used: i64) -> Device {
        Device {
            server: "a:4433".into(),
            code: code.into(),
            alias: None,
            name: format!("PC-{code}"),
            os: "Windows 11".into(),
            resume: Some([7; 16]),
            last_used,
            quality: Some(QualitySettings {
                fps: 60,
                bitrate_kbps: 8000,
                max_short: 1080,
                adaptive: true,
                codec: Codec::H265,
                draw_cursor: false,
                video_paused: false,
                riv_video_mask: 0,
            }),
            mouse: Some("game".into()),
            modifier_map: swap_ctrl_command(),
            auto_privacy: true,
            auto_host_mute: true,
            view_style: Some(ViewStyle::Native { percent: 150 }),
            virtual_layout: vec![],
            virtual_display: Some(VirtualDisplaySettings {
                width: 2560,
                height: 1440,
                follow: false,
                scale: 125,
            }),
            host_key: Some("ab".repeat(32)),
        }
    }

    #[test]
    fn virtual_layout_is_persisted_or_rejected_as_a_whole() {
        let mut d = device("482913", 1_762_597_230_000);
        let a = VirtualMonitor {
            settings: d.virtual_display.unwrap(),
            position: ExtensionPosition::Left,
        };
        let b = VirtualMonitor {
            settings: VirtualDisplaySettings {
                width: 1080,
                height: 1920,
                ..a.settings
            },
            position: ExtensionPosition::Above,
        };
        d.virtual_layout = vec![a, b];
        let text = to_table(&d).unwrap().to_string();
        let parse =
            |s: &str| from_table(s.parse::<toml_edit::DocumentMut>().unwrap().as_table()).unwrap();
        assert_eq!(parse(&text), d);
        assert_eq!(
            serde_json::to_value(&d).unwrap()["virtualLayout"][1]["position"],
            "above"
        );
        assert!(
            parse(&text.replace("above", "bad"))
                .virtual_layout
                .is_empty()
        );
        d.virtual_layout.push(VirtualMonitor {
            settings: Default::default(),
            ..b
        });
        assert!(!to_table(&d).unwrap().contains_key("virtual_layout"));
        assert!(normalize(vec![d])[0].virtual_layout.is_empty());
    }

    #[test]
    fn same_code_on_two_servers_keeps_both_devices() {
        let a = device("123456", 1);
        let b = Device {
            server: "b:4433".into(),
            last_used: 2,
            ..a.clone()
        };
        assert_eq!(normalize(vec![a.clone(), b.clone(), a.clone()]), vec![b, a]);
    }

    #[test]
    fn datetime_roundtrip() {
        for ms in [1_000, 951_782_400_000, 1_762_597_230_000, 4_102_444_799_000] {
            let dt = from_millis(ms).unwrap();
            assert_eq!(to_millis(&dt), Some(ms), "{dt}");
        }
        assert_eq!(
            from_millis(1_762_597_230_000).unwrap().to_string(),
            "2025-11-08T10:20:30Z"
        );
        // 别的时区写的也认
        let dt: Datetime = "2025-11-08T18:20:30+08:00".parse().unwrap();
        assert_eq!(to_millis(&dt), Some(1_762_597_230_000));
        assert_eq!(from_millis(0), None);
    }

    #[test]
    fn table_roundtrip() {
        let mut d = device("482913", 1_762_597_230_000);
        d.alias = Some("设计部".into());
        d.quality.as_mut().unwrap().codec = Codec::AV1High;
        let t = to_table(&d).unwrap();
        assert_eq!(from_table(&t), Some(d.clone()));
        // 没有可选项的也行
        let bare = Device {
            alias: None,
            os: String::new(),
            resume: None,
            quality: None,
            mouse: None,
            modifier_map: Default::default(),
            auto_privacy: false,
            auto_host_mute: false,
            view_style: None,
            virtual_display: None,
            last_used: 0,
            host_key: None,
            ..d.clone()
        };
        let bare_table = to_table(&bare).unwrap();
        assert!(!bare_table.contains_key("modifier_map"));
        assert!(!bare_table.contains_key("swap_ctrl_command"));
        assert!(!bare_table.contains_key("auto_privacy"));
        assert!(!bare_table.contains_key("auto_host_mute"));
        assert_eq!(from_table(&bare_table), Some(bare));
        assert_eq!(serde_json::to_value(&d).unwrap()["autoPrivacy"], true);
        assert_eq!(serde_json::to_value(&d).unwrap()["autoHostMute"], true);
        assert!(t.to_string().contains("mouse = \"game\""));
        // 完整的互换映射写文件时也带上旧开关：退回到旧版本也还是原来的行为
        assert!(t.to_string().contains("swap_ctrl_command = true"));
        // 自动（默认）和不认识的鼠标模式不写进文件，读回来是自动
        for m in ["auto", "warp"] {
            let other = Device {
                mouse: Some(m.into()),
                ..d.clone()
            };
            let t = to_table(&other).unwrap();
            assert!(!t.to_string().contains("mouse"), "{m}");
            assert_eq!(from_table(&t).unwrap().mouse, None);
            assert_eq!(normalize(vec![other])[0].mouse, None);
        }
    }

    #[test]
    fn display_preferences_roundtrip_and_ignore_bad_or_default_settings() {
        let mut d = device("123456", 0);
        d.view_style = Some(ViewStyle::LocalFit);
        let follow = VirtualDisplaySettings {
            width: 1440,
            height: 2560,
            follow: true,
            scale: 1,
        };
        d.virtual_display = Some(follow);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["viewStyle"]["mode"], "localFit");
        assert_eq!(json["virtualDisplay"]["scale"], 1);
        assert_eq!(serde_json::from_value::<Device>(json).unwrap(), d);
        assert_eq!(from_table(&to_table(&d).unwrap()), Some(d.clone()));

        // 只设置 Windows 缩放也要保留；两项都跟随主屏才是默认。
        d.virtual_display = Some(VirtualDisplaySettings {
            scale: 150,
            ..Default::default()
        });
        assert_eq!(from_table(&to_table(&d).unwrap()), Some(d.clone()));
        d.virtual_display = Some(VirtualDisplaySettings::default());
        assert!(!to_table(&d).unwrap().contains_key("virtual_display"));

        d.virtual_display = Some(VirtualDisplaySettings {
            scale: 120,
            ..follow
        });
        d.view_style = Some(ViewStyle::Native { percent: 999 });
        let table = to_table(&d).unwrap();
        assert!(!table.contains_key("view_style"));
        assert!(!table.contains_key("virtual_display"));
        let list = normalize(vec![d]);
        assert_eq!(list[0].virtual_display, None);
        assert_eq!(list[0].view_style, None);
    }

    #[test]
    fn hand_written_entries() {
        let doc: toml_edit::DocumentMut = r#"
[[device]]
code = "123456"

[[device]]
code = "654321"
name = "Mac"
auto_privacy = "true"
auto_host_mute = "true"
last_used = 2026-01-02T03:04:05Z
quality = { fps = 999, bitrate_kbps = 1, max_short = 0, adaptive = true, codec = "H264" }
view_style = { mode = "native", percent = 125 }
virtual_display = { width = 8192, height = 8192, follow = false, scale = 150 }

[[device]]
code = "777777"
quality = { fps = 30, bitrate_kbps = 4000, max_short = 720, adaptive = false, codec = "H265" }
view_style = { mode = "unknown" }
virtual_display = { width = 0, height = 0, follow = true, scale = 0 }

[[device]]
name = "no code"
"#
        .parse()
        .unwrap();
        let list = entries(&doc);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].code, "123456");
        assert_eq!(list[1].name, "Mac");
        assert!(list.iter().all(|d| !d.auto_privacy));
        assert!(list.iter().all(|d| !d.auto_host_mute));
        assert!(list[1].last_used > 0);
        // 帧率超出范围：画质整个不要，用控制台的默认
        assert_eq!(list[1].quality, None);
        assert_eq!(list[2].quality.map(|q| q.codec), Some(Codec::H265));
        assert!(
            list.iter()
                .all(|d| d.view_style.is_none() && d.virtual_display.is_none())
        );
        assert!(list.into_iter().all(|d| open(d).is_some()));
    }

    #[test]
    fn normalize_dedups_sorts_and_caps() {
        let mut list: Vec<Device> = (0..60)
            .map(|i| device(&format!("{}", 100_000 + i), i))
            .collect();
        list.push(device("100059", 1_000));
        list.push(device("012345", 5));
        list.push(device("12345", 5));
        let out = normalize(list);
        assert_eq!(out.len(), MAX);
        assert_eq!(out[0].code, "100059");
        assert_eq!(out[0].last_used, 1_000);
        assert!(out.iter().all(|d| valid_code(&d.code)));
    }

    /// 加密过的 code 写进文件、再读回来能解开（Windows：DPAPI；其它平台：原样）。时间只保存到秒
    #[test]
    fn sealed_code_roundtrip() {
        let d = device("482913", 1_762_597_230_000);
        let sealed = seal(d.clone()).unwrap();
        #[cfg(windows)]
        assert_ne!(sealed.code, "482913");
        let back = from_table(&to_table(&sealed).unwrap()).unwrap();
        assert_eq!(open(back), Some(d));
        // 坏了的解不开：不显示（Windows 上原样保留）
        let broken = Device {
            code: "AAAA".into(),
            ..device("482913", 1)
        };
        assert_eq!(open(broken), None);
    }
}
