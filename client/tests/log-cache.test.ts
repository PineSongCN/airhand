import assert from "node:assert/strict";
import { test } from "node:test";
import { formatBytes, formatTime } from "../src/lib/log-cache.ts";

test("formatBytes: 小于 1 KiB 给整数 B", () => {
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(1023), "1023 B");
});

test("formatBytes: KiB/MB/GB 一位小数，超过 100 给整数", () => {
  assert.equal(formatBytes(1024), "1.0 KB");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(100 * 1024), "100 KB");
  assert.equal(formatBytes(250 * 1024), "250 KB");
  assert.equal(formatBytes(1024 * 1024), "1.0 MB");
  assert.equal(formatBytes(3 * 1024 * 1024 * 1024), "3.0 GB");
});

test("formatBytes: 非法输入当 0", () => {
  assert.equal(formatBytes(-5), "0 B");
  assert.equal(formatBytes(Number.NaN), "0 B");
  assert.equal(formatBytes(Number.POSITIVE_INFINITY), "0 B");
});

test("formatTime: 毫秒时间戳格式化成非空本地时间；非法值给空串", () => {
  const s = formatTime(Date.UTC(2026, 11, 24, 8, 0, 0));
  assert.ok(s.length > 0);
  assert.equal(formatTime(0), "");
  assert.equal(formatTime(Number.NaN), "");
  assert.equal(formatTime(-1), "");
});