fn main() {
    // Media Foundation 延迟加载：Windows N/KN 版（未装媒体功能包）没有 mfplat.dll，
    // 延迟加载后程序仍能启动，并自动回退到软件编码。
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows-msvc") {
        println!("cargo:rustc-link-arg=/DELAYLOAD:mfplat.dll");
        // 链接参数对这个包的所有目标生效：没有用到 Media Foundation 的（airhand.exe 的单元测试程序）链接器会报
        // LNK4199（没有来自 mfplat.dll 的导入，忽略 /DELAYLOAD）。本来就是无事可做，不算问题
        println!("cargo:rustc-link-arg=/IGNORE:4199");
        println!("cargo:rustc-link-lib=delayimp");
        // WebView2 全屏测试也要链接 tauri-build 生成的 resource.lib（Common Controls v6）。
        println!(
            "cargo:rustc-link-search=native={}",
            std::env::var("OUT_DIR").unwrap()
        );
    }
    if target.contains("windows-gnu") {
        // MinGW 构建出来的 airhand.exe 动态依赖 libstdc++_64-6.dll 和 libgcc_s_seh_64-1.dll
        //（C++ 代码来自 openh264）。装到没有编译环境的机器上，这两个 DLL 必须待在 exe 旁边，
        // 见 tauri.windows.conf.json 的 bundle.resources 与 src-tauri/windows/mingw/。
        // 这里只检查它们还在，避免换工具链后忘了同步。
        let dir = std::path::Path::new("windows/mingw");
        for dll in ["libstdc++_64-6.dll", "libgcc_s_seh_64-1.dll"] {
            if !dir.join(dll).is_file() {
                println!("cargo:warning=windows/mingw/{dll} 不存在：安装后 airhand.exe 会因为找不到这个 DLL 起不来");
            }
        }
        shared_libgcc();
    }
    let mic = "src/host/mic";
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            let output = "src/host/audio/output.c";
            println!("cargo:rerun-if-changed={output}");
            cc::Build::new().file(output).compile("airhand_output");
            println!("cargo:rerun-if-changed={mic}/pcm.h");
            println!("cargo:rerun-if-changed={mic}/tap.m");
            cc::Build::new()
                .std("gnu11")
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .file(format!("{mic}/tap.m"))
                .compile("airhand_mic");
            // 补屏的虚拟显示器（见 src/host/virtual_display/mac.rs）
            let vd = "src/host/virtual_display/mac.m";
            println!("cargo:rerun-if-changed={vd}");
            cc::Build::new()
                .std("gnu11")
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .file(vd)
                .compile("airhand_vd");
            // 防窥模式盖在本机显示器上的黑窗口（见 src/host/virtual_display/curtain.rs）
            let curtain = "src/host/virtual_display/curtain.m";
            let annotation = "src/host/annotation/macos.m";
            println!("cargo:rerun-if-changed={curtain}");
            println!("cargo:rerun-if-changed={annotation}");
            cc::Build::new()
                .std("gnu11")
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .file(curtain)
                .file(annotation)
                .compile("airhand_curtain");
            let video = "src/metal/player.m";
            println!("cargo:rerun-if-changed={video}");
            cc::Build::new()
                .std("gnu11")
                .flag("-fobjc-arc")
                .flag("-fblocks")
                .file(video)
                .compile("airhand_metal");
            awdl_helper();
            for framework in [
                "AppKit",
                "AVFAudio",
                "CoreAudio",
                "CoreGraphics",
                "CoreMedia",
                "CoreVideo",
                "Foundation",
                "Metal",
                "MetalPerformanceShaders",
                "QuartzCore",
                "VideoToolbox",
            ] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
        }
        Ok("linux") => {
            println!("cargo:rerun-if-changed={mic}/pcm.h");
            println!("cargo:rerun-if-changed={mic}/pipewire.c");
            let pw = pkg_config::Config::new()
                .cargo_metadata(false)
                .atleast_version("0.3.49")
                .probe("libpipewire-0.3")
                .expect("install libpipewire-0.3-dev to build the virtual microphone");
            cc::Build::new()
                .std("gnu11")
                .includes(pw.include_paths)
                .file(format!("{mic}/pipewire.c"))
                .compile("airhand_mic");
            // The archive that references PipeWire must precede it in the ELF linker's input.
            for path in pw.link_paths {
                println!("cargo:rustc-link-search=native={}", path.display());
            }
            for lib in pw.libs {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        _ => {}
    }
    tauri_build::build()
}

/// macOS：远程控制时暂停 AWDL 的助手（src/awdl/helper.c）是一个单独的可执行文件，由 launchd 以 root 身份运行。
/// 编译到 OUT_DIR 里，再整个放进 Airhand 的可执行文件（`include_bytes!`）：安装时由管理员权限的脚本写到
/// /Library/PrivilegedHelperTools（见 src/awdl/helper.rs），不经过普通用户写得了的临时文件。
/// 编译器和目标架构（交叉编译 Intel 版时是 x86_64）由 cc 按 `--target` 定；连接器给 Apple 芯片的可执行文件自动签上 ad-hoc 签名
fn awdl_helper() {
    let src = "src/awdl/helper.c";
    println!("cargo:rerun-if-changed={src}");
    let out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("airhand-awdl");
    let compiler = cc::Build::new()
        .std("gnu11")
        .opt_level(2)
        .debug(false)
        .warnings(true)
        .get_compiler();
    let status = compiler
        .to_command()
        .arg(src)
        .arg("-o")
        .arg(&out)
        // 不要调试信息、本地符号：只是一个很小的守护进程
        .args(["-Wl,-dead_strip", "-Wl,-S", "-Wl,-x"])
        .status()
        .expect("run the C compiler for the AWDL helper");
    assert!(status.success(), "compiling {src} failed");
}

/// 让 exe 和 libstdc++ 共用**同一份**异常展开实现（libgcc_s.dll），不要各带一份。
///
/// rustc 给 windows-gnu 目标固定传 `-lgcc_eh`，把 libgcc 的展开实现静态链进 exe；而
/// libstdc++_64-6.dll 另有一份在 libgcc_s.dll 里。两份展开表同时存在时，DLL 一加载就
/// 踩到 0xC0000005（安装器里的表现是「无法安装 Airhand 系统服务 (-1073741819)」）。
///
/// 做法：把 libgcc_s 的导入库改名叫 libgcc_eh.a 放进一个目录，排在链接器搜索路径最前面，
/// 这样 `-lgcc_eh` 命中的是「导入 libgcc_s.dll」而不是静态实现 —— 效果等同 gcc 的
/// `-shared-libgcc`（rustc 没给这个开关留位置，只能这么绕）。
fn shared_libgcc() {
    use std::path::{Path, PathBuf};

    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };

    // 问编译器要库的位置（不同发行版目录、文件名都不一样，别写死）
    let find = |name: &str| -> Option<String> {
        cc::Build::new()
            .get_compiler()
            .to_command()
            .args([format!("-print-file-name={name}")])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            // 找不到时 gcc 原样回显文件名
            .filter(|p| p.len() > name.len() && Path::new(p).is_file())
    };

    let Some(import_lib) = find("libgcc_s.a") else {
        println!("cargo:warning=找不到 libgcc_s 的导入库，exe 里会同时有两份异常展开实现");
        return;
    };

    let dir = PathBuf::from(out_dir).join("gcc-shared");
    let dest = dir.join("libgcc_eh.a");
    let same = std::fs::metadata(&import_lib).ok().map(|m| m.len())
        == std::fs::metadata(&dest).ok().map(|m| m.len());
    if !same {
        let _ = std::fs::remove_dir_all(&dir);
        if std::fs::create_dir_all(&dir).is_err() || std::fs::copy(&import_lib, &dest).is_err() {
            println!("cargo:warning=复制 {import_lib} 到 {} 失败", dest.display());
            return;
        }
    }
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rerun-if-changed={import_lib}");

    // 静态 libgcc_eh 顺带提供过 __*_chk 与 __stack_chk_fail（-fstack-protector / 带 _FORTIFY
    // 编的 C 代码要用）。__stack_chk_fail 由 src/main.rs 自己给，这样 libssp.a 里的 ssp.o
    // （它要牵连 crypt32）不会被拉进来，只会拉进 memset-chk.o 这些
    if let Some(ssp) = find("libssp.a") {
        if let Some(parent) = Path::new(&ssp).parent() {
            println!("cargo:rustc-link-search=native={}", parent.display());
        }
        // 写在命令行末尾，保证排在依赖它的静态库之后
        println!("cargo:rustc-link-arg=-l:libssp.a");
        // src/main.rs 里的两个实现要显式「当作被引用」，否则 --gc-sections 会把它们删掉，
        // libssp.a 又会去拉 ssp.o
        println!("cargo:rustc-link-arg=-Wl,--undefined=__stack_chk_fail");
        println!("cargo:rustc-link-arg=-Wl,--undefined=__chk_fail");
        println!("cargo:rustc-link-arg=-Wl,--undefined=__stack_chk_guard");
    }
}
