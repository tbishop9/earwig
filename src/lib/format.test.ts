import { describe, expect, it } from "vitest";
import { accelerator, formatBytes, formatDb, formatElapsed, fromDb, meterPosition, prettyAccelerator, toDb } from "./format";

describe("format", () => {
  it("elapsed", () => {
    expect(formatElapsed(0)).toBe("00:00");
    expect(formatElapsed(65.9)).toBe("01:05");
    expect(formatElapsed(3725)).toBe("1:02:05");
  });
  it("bytes", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(50 * 1024 * 1024)).toBe("50 MB");
  });
  it("db round trip", () => {
    expect(toDb(1)).toBe(0);
    expect(fromDb(-6)).toBeCloseTo(0.501, 3);
    expect(toDb(0)).toBe(-Infinity);
    expect(formatDb(3.04)).toBe("+3.0 dB");
    expect(formatDb(-12.26)).toBe("−12.3 dB");
    expect(formatDb(-Infinity)).toBe("−∞ dB");
  });
  it("meter position", () => {
    expect(meterPosition(-Infinity)).toBe(0);
    expect(meterPosition(-60)).toBe(0);
    expect(meterPosition(-30)).toBeCloseTo(0.5);
    expect(meterPosition(3)).toBe(1);
  });
  it("accelerators", () => {
    const base = { key: "r", code: "KeyR", ctrlKey: true, altKey: true, shiftKey: false, metaKey: false };
    expect(accelerator(base)).toBe("CommandOrControl+Alt+R");
    expect(accelerator({ ...base, ctrlKey: false, altKey: false })).toBeNull();
    expect(accelerator({ ...base, code: "ControlLeft" })).toBeNull();
    expect(prettyAccelerator("CommandOrControl+Alt+R")).toBe("Ctrl + Alt + R");
  });
});
