//! 控制台的窗口偏好，按登录用户存在 `console.json` 里。和 [`crate::toolbar`] 一个道理：Windows 为所有用户
//! 安装时 config.toml 由服务维护、所有账户共用，控制端自己的界面偏好不该写进去，也不用经服务转一道手。

use std::io::Read;
use std::path::Path;

use airhand_link::Problem;
use serde::{Deserialize, Serialize};
use tauri::Manager;

const FILE: &str = "console.json";

#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ConsolePrefs {
    /// 新会话连上之后自动搬进独立窗口（见界面的 `lib/session.ts` 的 `autoHostWindow`）。默认关：
    /// 凭空多开一个窗口得用户自己在设置里选
    pub host_window_default: bool,
}

fn load(path: &Path) -> Option<ConsolePrefs> {
    let file = std::fs::File::open(path).ok()?;
    serde_json::from_reader(file.take(256)).ok()
}

pub(crate) fn initial(app: &tauri::AppHandle) -> ConsolePrefs {
    crate::user_file(app, FILE)
        .ok()
        .and_then(|path| load(&path))
        .unwrap_or_default()
}

fn save(path: &Path, prefs: &ConsolePrefs) -> anyhow::Result<()> {
    crate::config::write_atomic(path, &serde_json::to_vec(prefs)?)
}

#[tauri::command]
pub(crate) async fn console_prefs_save(window: tauri::WebviewWindow, prefs: ConsolePrefs) -> Result<(), Problem> {
    if window.label() != crate::CONSOLE {
        return Err(Problem::NoSession);
    }
    let path = crate::user_file(window.app_handle(), FILE)?;
    tauri::async_runtime::spawn_blocking(move || save(&path, &prefs))
        .await
        .map_err(Problem::failed)?
        .map_err(Problem::failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_default_window_across_webviews() {
        let dir = std::env::temp_dir().join(format!("airhand-console-prefs-{}", rand::random::<u64>()));
        let path = dir.join(FILE);
        assert!(!load(&path).unwrap_or_default().host_window_default, "没记过时是关");
        for on in [true, false] {
            let prefs = ConsolePrefs { host_window_default: on };
            save(&path, &prefs).unwrap();
            assert_eq!(load(&path), Some(prefs));
        }
        // 认不出来的内容当没记过（和 toolbar.json 一样），不报错挡住控制台
        std::fs::write(&path, r#"{"hostWindowDefault":"yes"}"#).unwrap();
        assert!(load(&path).is_none());
        std::fs::write(&path, r#"{}"#).unwrap();
        assert_eq!(load(&path), Some(ConsolePrefs::default()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}