/// <reference types="vite/client" />
import { afterEach, expect, test, vi } from "vitest";
import script from "../../src/init.js?raw";

afterEach(() => { vi.unstubAllGlobals(); });

test("reports paint once after two frames and handles rejection", async () => {
  const frame = vi.fn();
  const invoke = vi.fn().mockRejectedValue(new Error("denied"));
  vi.stubGlobal("requestAnimationFrame", frame);
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  const painted = window.eval(script);
  expect(frame).toHaveBeenCalledOnce();
  frame.mock.calls[0][0]();
  await Promise.resolve();
  expect(invoke).not.toHaveBeenCalled();
  frame.mock.calls[1][0]();
  await painted;
  expect(frame).toHaveBeenCalledTimes(2);
  expect(invoke.mock.calls).toEqual([["plugin:duckpanel|painted"]]);
});

test("missing animation frames or IPC are harmless", () => {
  const invoke = vi.fn();
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  vi.stubGlobal("requestAnimationFrame", undefined);
  window.eval(script);
  vi.stubGlobal("__TAURI_INTERNALS__", undefined);
  vi.stubGlobal("requestAnimationFrame", (run: () => void) => run());
  window.eval(script);
  expect(invoke).not.toHaveBeenCalled();
});
