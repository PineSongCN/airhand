// 发布版不显示控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// MinGW 构建里 `-lgcc_eh` 被换成了 libgcc_s 的导入库（见 build.rs：exe 不能自带第二份
/// 异常展开实现），它原来顺带提供的两个「检查失败就结束进程」的符号就没人给了：
///
/// * `__stack_chk_fail`：`-fstack-protector` 编的 C 代码（OpenH264、libopus）在函数返回前
///   发现栈上的哨兵被改了就要调它；
/// * `__chk_fail`：带 `_FORTIFY_SOURCE` 的 `memcpy` / `memset` 等越界时调它（libssp.a 里的
///   `*-chk.o` 只引用它，自己实现掉就不会把 libssp 的 `ssp.o` 拉进来 —— 那个还要牵连
///   crypt32 和几个 POSIX 符号）。
///
/// 只有内存真的被写坏才会走到这里，按致命错误处理。
#[cfg(all(windows, target_env = "gnu"))]
mod stack_guard {
    /// 栈上哨兵的值。gcc 每次函数返回都拿它和自己压进栈的那个比，必须是个稳定的常数，
    /// 而且最高字节是 0（字符串拷贝被截断时不会正好拼出一个合法哨兵）。
    #[unsafe(no_mangle)]
    pub static mut __stack_chk_guard: usize = 0x0000_0aff_0aff_0aff;

    #[unsafe(no_mangle)]
    pub extern "C" fn __stack_chk_fail() -> ! {
        std::process::abort()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn __chk_fail() -> ! {
        std::process::abort()
    }
}

fn main() {
    airhand_lib::run();
}
