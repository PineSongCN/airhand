//! W3C `KeyboardEvent.code` → USB HID usage 和兼容路径的 PC/AT Set-1 扫描码。
//! 两条路径都按物理键，布局和输入法由被控端决定。

use airhand_dock::HidKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub hid: Option<HidKey>,
    pub win: WinKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WinKey {
    /// (扫描码, 是否 E0 扩展)
    Scan(u16, bool),
    /// 没有稳定扫描码的按键（Pause）
    Vk(u16),
}

pub fn lookup(code: &str) -> Option<Key> {
    use HidKey::{Consumer, Keyboard};
    use WinKey::{Scan, Vk};
    let key = |usage, scan| Key {
        hid: Some(Keyboard(usage)),
        win: Scan(scan, false),
    };
    let ext = |usage, scan| Key {
        hid: Some(Keyboard(usage)),
        win: Scan(scan, true),
    };
    let media = |usage, scan| Key {
        hid: Some(Consumer(usage)),
        win: Scan(scan, true),
    };
    let system = |scan| Key {
        hid: None,
        win: Scan(scan, true),
    };
    Some(match code {
        "KeyA" => key(0x04, 0x1e),
        "KeyB" => key(0x05, 0x30),
        "KeyC" => key(0x06, 0x2e),
        "KeyD" => key(0x07, 0x20),
        "KeyE" => key(0x08, 0x12),
        "KeyF" => key(0x09, 0x21),
        "KeyG" => key(0x0a, 0x22),
        "KeyH" => key(0x0b, 0x23),
        "KeyI" => key(0x0c, 0x17),
        "KeyJ" => key(0x0d, 0x24),
        "KeyK" => key(0x0e, 0x25),
        "KeyL" => key(0x0f, 0x26),
        "KeyM" => key(0x10, 0x32),
        "KeyN" => key(0x11, 0x31),
        "KeyO" => key(0x12, 0x18),
        "KeyP" => key(0x13, 0x19),
        "KeyQ" => key(0x14, 0x10),
        "KeyR" => key(0x15, 0x13),
        "KeyS" => key(0x16, 0x1f),
        "KeyT" => key(0x17, 0x14),
        "KeyU" => key(0x18, 0x16),
        "KeyV" => key(0x19, 0x2f),
        "KeyW" => key(0x1a, 0x11),
        "KeyX" => key(0x1b, 0x2d),
        "KeyY" => key(0x1c, 0x15),
        "KeyZ" => key(0x1d, 0x2c),
        "Digit1" => key(0x1e, 0x02),
        "Digit2" => key(0x1f, 0x03),
        "Digit3" => key(0x20, 0x04),
        "Digit4" => key(0x21, 0x05),
        "Digit5" => key(0x22, 0x06),
        "Digit6" => key(0x23, 0x07),
        "Digit7" => key(0x24, 0x08),
        "Digit8" => key(0x25, 0x09),
        "Digit9" => key(0x26, 0x0a),
        "Digit0" => key(0x27, 0x0b),
        "Enter" => key(0x28, 0x1c),
        "Escape" => key(0x29, 0x01),
        "Backspace" => key(0x2a, 0x0e),
        "Tab" => key(0x2b, 0x0f),
        "Space" => key(0x2c, 0x39),
        "Minus" => key(0x2d, 0x0c),
        "Equal" => key(0x2e, 0x0d),
        "BracketLeft" => key(0x2f, 0x1a),
        "BracketRight" => key(0x30, 0x1b),
        "Backslash" => key(0x31, 0x2b),
        "Semicolon" => key(0x33, 0x27),
        "Quote" => key(0x34, 0x28),
        "Backquote" => key(0x35, 0x29),
        "Comma" => key(0x36, 0x33),
        "Period" => key(0x37, 0x34),
        "Slash" => key(0x38, 0x35),
        "CapsLock" => key(0x39, 0x3a),
        "F1" => key(0x3a, 0x3b),
        "F2" => key(0x3b, 0x3c),
        "F3" => key(0x3c, 0x3d),
        "F4" => key(0x3d, 0x3e),
        "F5" => key(0x3e, 0x3f),
        "F6" => key(0x3f, 0x40),
        "F7" => key(0x40, 0x41),
        "F8" => key(0x41, 0x42),
        "F9" => key(0x42, 0x43),
        "F10" => key(0x43, 0x44),
        "F11" => key(0x44, 0x57),
        "F12" => key(0x45, 0x58),
        "PrintScreen" => ext(0x46, 0x37),
        "ScrollLock" => key(0x47, 0x46),
        "Pause" => Key {
            hid: Some(Keyboard(0x48)),
            win: Vk(0x13),
        },
        "Insert" => ext(0x49, 0x52),
        "Home" => ext(0x4a, 0x47),
        "PageUp" => ext(0x4b, 0x49),
        "Delete" => ext(0x4c, 0x53),
        "End" => ext(0x4d, 0x4f),
        "PageDown" => ext(0x4e, 0x51),
        "ArrowRight" => ext(0x4f, 0x4d),
        "ArrowLeft" => ext(0x50, 0x4b),
        "ArrowDown" => ext(0x51, 0x50),
        "ArrowUp" => ext(0x52, 0x48),
        // NumLock 不是 E0 扩展键（微软 Keyboard Input Overview 的 Extended-Key Flag）：
        // 0x45 才是 NumLock，E0 45 是 Pause 的兼容码。写成扩展键会让远端按 NumLock 变成 Pause，
        // NumLock 状态切不过来，小键盘数字就被当成 Home / 方向键。
        "NumLock" => key(0x53, 0x45),
        "NumpadDivide" => ext(0x54, 0x35),
        "NumpadMultiply" => key(0x55, 0x37),
        "NumpadSubtract" => key(0x56, 0x4a),
        "NumpadAdd" => key(0x57, 0x4e),
        "NumpadEnter" => ext(0x58, 0x1c),
        "Numpad1" => key(0x59, 0x4f),
        "Numpad2" => key(0x5a, 0x50),
        "Numpad3" => key(0x5b, 0x51),
        "Numpad4" => key(0x5c, 0x4b),
        "Numpad5" => key(0x5d, 0x4c),
        "Numpad6" => key(0x5e, 0x4d),
        "Numpad7" => key(0x5f, 0x47),
        "Numpad8" => key(0x60, 0x48),
        "Numpad9" => key(0x61, 0x49),
        "Numpad0" => key(0x62, 0x52),
        "NumpadDecimal" => key(0x63, 0x53),
        "IntlBackslash" => key(0x64, 0x56),
        "ContextMenu" => ext(0x65, 0x5d),
        "NumpadEqual" => key(0x67, 0x59),
        "F13" => key(0x68, 0x64),
        "F14" => key(0x69, 0x65),
        "F15" => key(0x6a, 0x66),
        "F16" => key(0x6b, 0x67),
        "F17" => key(0x6c, 0x68),
        "F18" => key(0x6d, 0x69),
        "F19" => key(0x6e, 0x6a),
        "F20" => key(0x6f, 0x6b),
        "F21" => key(0x70, 0x6c),
        "F22" => key(0x71, 0x6d),
        "F23" => key(0x72, 0x6e),
        "F24" => key(0x73, 0x76),
        "NumpadComma" => key(0x85, 0x7e),
        "IntlRo" => key(0x87, 0x73),
        "KanaMode" => key(0x88, 0x70),
        "IntlYen" => key(0x89, 0x7d),
        "Convert" => key(0x8a, 0x79),
        "NonConvert" => key(0x8b, 0x7b),
        "Lang1" => key(0x90, 0xf2),
        "Lang2" => key(0x91, 0xf1),
        "ControlLeft" => key(0xe0, 0x1d),
        "ShiftLeft" => key(0xe1, 0x2a),
        "AltLeft" => key(0xe2, 0x38),
        "MetaLeft" | "OSLeft" => ext(0xe3, 0x5b),
        "ControlRight" => ext(0xe4, 0x1d),
        "ShiftRight" => key(0xe5, 0x36),
        "AltRight" => ext(0xe6, 0x38),
        "MetaRight" | "OSRight" => ext(0xe7, 0x5c),
        "MediaTrackPrevious" => media(0xb6, 0x10),
        "MediaTrackNext" => media(0xb5, 0x19),
        "AudioVolumeMute" => media(0xe2, 0x20),
        "LaunchApp2" => media(0x192, 0x21),
        "MediaPlayPause" => media(0xcd, 0x22),
        "MediaStop" => media(0xb7, 0x24),
        "AudioVolumeDown" => media(0xea, 0x2e),
        "AudioVolumeUp" => media(0xe9, 0x30),
        "BrowserHome" => media(0x223, 0x32),
        "BrowserSearch" => media(0x221, 0x65),
        "BrowserFavorites" => media(0x22a, 0x66),
        "BrowserRefresh" => media(0x227, 0x67),
        "BrowserStop" => media(0x226, 0x68),
        "BrowserForward" => media(0x225, 0x69),
        "BrowserBack" => media(0x224, 0x6a),
        "LaunchApp1" => media(0x194, 0x6b),
        "LaunchMail" => media(0x18a, 0x6c),
        "MediaSelect" => media(0x183, 0x6d),
        // 保留旧语义，不另挂一个电源管理设备。
        "Power" => system(0x5e),
        "Sleep" => system(0x5f),
        "WakeUp" => system(0x63),
        _ => return None,
    })
}

/// [`lookup`] 的反查：低级键盘钩子拿到的 Set-1 扫描码（含 E0 扩展标志）→ W3C `KeyboardEvent.code` 名字，
/// 供 `keygrab.rs` 把钩子按键翻译成和网页事件一样的 code。
///
/// 清单只收 [`lookup`] 里走 [`WinKey::Scan`] 的规范名：`OSLeft` / `OSRight` 这类别名不用列
/// （反查统一回到 `MetaLeft` / `MetaRight`）；`Pause` 是 [`WinKey::Vk`]，由调用方按虚拟键码特判。
/// 新增 / 改名键位时同步这张表，下面的 roundtrip 测试会保证每个名字都查得到、扫得回去。
pub(crate) fn code(scan: u16, extended: bool) -> Option<&'static str> {
    CODE_NAMES.iter().copied().find(|name| {
        matches!(
            lookup(name).map(|k| k.win),
            Some(WinKey::Scan(s, e)) if s == scan && e == extended
        )
    })
}

const CODE_NAMES: &[&str] = &[
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH",
    "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN", "KeyO", "KeyP",
    "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX",
    "KeyY", "KeyZ", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6",
    "Digit7", "Digit8", "Digit9", "Digit0", "Enter", "Escape", "Backspace", "Tab",
    "Space", "Minus", "Equal", "BracketLeft", "BracketRight", "Backslash", "Semicolon", "Quote",
    "Backquote", "Comma", "Period", "Slash", "CapsLock", "F1", "F2", "F3",
    "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11",
    "F12", "PrintScreen", "ScrollLock", "Insert", "Home", "PageUp", "Delete", "End",
    "PageDown", "ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp", "NumLock", "NumpadDivide", "NumpadMultiply",
    "NumpadSubtract", "NumpadAdd", "NumpadEnter", "Numpad1", "Numpad2", "Numpad3", "Numpad4", "Numpad5",
    "Numpad6", "Numpad7", "Numpad8", "Numpad9", "Numpad0", "NumpadDecimal", "IntlBackslash", "ContextMenu",
    "NumpadEqual", "F13", "F14", "F15", "F16", "F17", "F18", "F19",
    "F20", "F21", "F22", "F23", "F24", "NumpadComma", "IntlRo", "KanaMode",
    "IntlYen", "Convert", "NonConvert", "Lang1", "Lang2", "ControlLeft", "ShiftLeft", "AltLeft",
    "MetaLeft", "ControlRight", "ShiftRight", "AltRight", "MetaRight", "MediaTrackPrevious", "MediaTrackNext", "AudioVolumeMute",
    "LaunchApp2", "MediaPlayPause", "MediaStop", "AudioVolumeDown", "AudioVolumeUp", "BrowserHome", "BrowserSearch", "BrowserFavorites",
    "BrowserRefresh", "BrowserStop", "BrowserForward", "BrowserBack", "LaunchApp1", "LaunchMail", "MediaSelect", "Power",
    "Sleep", "WakeUp",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_keys_keep_their_location_and_aliases() {
        use HidKey::{Consumer, Keyboard};
        let hid = |code| lookup(code).unwrap().hid;
        assert_eq!(hid("KeyA"), Some(Keyboard(4)));
        assert_eq!(hid("Enter"), Some(Keyboard(0x28)));
        assert_eq!(hid("NumpadEnter"), Some(Keyboard(0x58)));
        assert_eq!(hid("ControlRight"), Some(Keyboard(0xe4)));
        assert_eq!(lookup("OSLeft"), lookup("MetaLeft"));
        assert_eq!(hid("MediaPlayPause"), Some(Consumer(0xcd)));
        assert_eq!(hid("Power"), None);
        assert!(lookup("Unidentified").is_none());
    }

    #[test]
    fn scan_codes_round_trip_to_the_same_code_name() {
        // 反查表覆盖 lookup 里所有走扫描码的规范名，且 (扫描码, E0) 反查回同一个名字
        for name in CODE_NAMES {
            let Some(Key { win: WinKey::Scan(scan, extended), .. }) = lookup(name) else {
                panic!("{name} should map to a scan code");
            };
            assert_eq!(
                code(scan, extended),
                Some(*name),
                "reverse lookup for {name} ({scan:#04x}, extended={extended})"
            );
        }
        // 经典的同扫描码、靠 E0 区分的键位不能互相认错
        assert_eq!(code(0x53, false), Some("NumpadDecimal"));
        assert_eq!(code(0x53, true), Some("Delete"));
        assert_eq!(code(0x47, false), Some("Numpad7"));
        assert_eq!(code(0x47, true), Some("Home"));
        assert_eq!(code(0x1d, false), Some("ControlLeft"));
        assert_eq!(code(0x1d, true), Some("ControlRight"));
        assert_eq!(code(0x5b, true), Some("MetaLeft"));
        // 注意 Pause 的 0x13 是虚拟键码（WinKey::Vk），和 KeyR 的扫描码 0x13 不是一回事：
        // 钩子在调用 code() 之前已按 vkCode 特判 Pause
        assert_eq!(code(0x13, false), Some("KeyR"));
    }
}
