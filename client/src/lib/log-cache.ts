// 设置页「缓存」用的小工具（见 components/CachePage.tsx）。单独放这里是为了能被 tests/ 直接测。

/** 字节数显示成易读的形式：小于 1 KiB 给整数 B，其余按 1024 进制保留一位小数（超过 100 给整数） */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = bytes / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

/** 修改时间（Unix 毫秒）显示成本地日期时间；读不出来给空串 */
export function formatTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return "";
  }
}