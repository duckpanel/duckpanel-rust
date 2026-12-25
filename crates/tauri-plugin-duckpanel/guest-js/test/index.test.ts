import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, test, vi } from "vitest";
import { track } from "../index";

afterEach(() => {
  clearMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

test("track forwards the event to Duckpanel", async () => {
  const calls: unknown[] = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
  });
  await track("started");
  expect(calls).toEqual([["plugin:duckpanel|track", { event: "started" }]]);
});

import * as sdk from "../index";

test("forwards command arguments and returns the IPC answers", async () => {
  const calls: unknown[] = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
    return command.endsWith("has_opted_out");
  });
  const props = { n: 4 };
  const ttl = { weeks: 1 };
  await sdk.track("opened", props, ttl);
  await sdk.identify("u");
  await sdk.group("company", "acme", { plan: "pro" });
  await sdk.group("team", null);
  await sdk.register(props);
  await sdk.setUserProperties(props);
  await sdk.setOnce(props);
  await sdk.increment("hits", 2);
  await sdk.reset();
  await sdk.optOut();
  expect(await sdk.hasOptedOut()).toBe(true);
  await sdk.optIn();
  expect(await sdk.flush()).toBe(false);
  expect(calls).toEqual([
    ["plugin:duckpanel|track", { event: "opened", props, ttl }],
    ["plugin:duckpanel|identify", { userId: "u" }],
    ["plugin:duckpanel|group", { type: "company", groupId: "acme", props: { plan: "pro" } }],
    ["plugin:duckpanel|group", { type: "team", groupId: null }],
    ["plugin:duckpanel|register", { props }],
    ["plugin:duckpanel|set_user_properties", { props }],
    ["plugin:duckpanel|set_once", { props }],
    ["plugin:duckpanel|increment", { name: "hits", by: 2 }],
    ["plugin:duckpanel|reset", {}],
    ["plugin:duckpanel|opt_out", {}],
    ["plugin:duckpanel|has_opted_out", {}],
    ["plugin:duckpanel|opt_in", {}],
    ["plugin:duckpanel|flush", {}],
  ]);
});

test("manual reports omit the unhandled flag", async () => {
  const calls: unknown[] = [];
  mockIPC((command, args) => { calls.push([command, args]); });
  await sdk.captureError({ name: "Error", message: "caught" });
  expect(calls).toStrictEqual([
    ["plugin:duckpanel|capture_error", { name: "Error", message: "caught" }],
  ]);
});

test("forwards each window failure once even after repeated installation", () => {
  const calls: unknown[] = [];
  mockIPC((command, args) => { calls.push([command, args]); });
  sdk.captureErrors();
  sdk.captureErrors();
  const error = new TypeError("bad");
  const reason = new RangeError("outside");
  window.dispatchEvent(new ErrorEvent("error", { error }));
  for (const value of [reason, "offline"]) {
    window.dispatchEvent(Object.assign(new Event("unhandledrejection"), { reason: value }));
  }
  const command = "plugin:duckpanel|capture_error";
  expect(calls).toEqual([
    [command, { unhandled: true, name: error.name, message: error.message, stack: error.stack, context: {} }],
    [command, { unhandled: true, name: reason.name, message: reason.message, stack: reason.stack, context: {} }],
    [command, { unhandled: true, name: "Error", message: "offline", context: {} }],
  ]);
});

test("forwards timers and returns the route name", async () => {
  const calls: unknown[] = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
    if (command.endsWith("|route_name")) return "/orders/*";
  });
  await sdk.time("load");
  await sdk.timeEnd("load", { n: 1 });
  expect(await sdk.routeName("/orders/8841")).toBe("/orders/*");
  expect(calls).toEqual([
    ["plugin:duckpanel|time", { name: "load" }],
    ["plugin:duckpanel|time_end", { name: "load", props: { n: 1 } }],
    ["plugin:duckpanel|route_name", { route: "/orders/8841" }],
  ]);
});

test.each(["screen", "route"] as const)("%s measures through the next frame", async (command) => {
  let now = 10;
  vi.spyOn(performance, "now").mockImplementation(() => now);
  const frame = vi.fn();
  vi.stubGlobal("requestAnimationFrame", frame);
  const calls: unknown[] = [];
  mockIPC((cmd, args) => {
    calls.push([cmd, args]);
    now = 50;
  });
  const args = command === "screen" ? { name: "Cart" } : { path: "/orders/8841" };
  const pending = command === "screen" ? sdk.screen("Cart") : sdk.route("/orders/8841");
  expect(frame).not.toHaveBeenCalled();
  await pending;
  expect(calls).toEqual([["plugin:duckpanel|" + command, args]]);
  expect(frame).toHaveBeenCalledOnce();
  now = 250;
  frame.mock.calls[0][0]();
  expect(calls[1]).toEqual(["plugin:duckpanel|screen_load", { duration_ms: 240 }]);
});

test("failed screen and route calls resolve without scheduling a load", async () => {
  const frame = vi.fn();
  vi.stubGlobal("requestAnimationFrame", frame);
  mockIPC(async () => { throw new Error("denied"); });
  await sdk.screen("Cart");
  await sdk.route("/");
  expect(frame).not.toHaveBeenCalled();
});

test("an empty screen never schedules a load for the previous screen", async () => {
  const frame = vi.fn();
  vi.stubGlobal("requestAnimationFrame", frame);
  const invoke = vi.fn();
  mockIPC(invoke);
  await sdk.screen("");
  expect(invoke).not.toHaveBeenCalled();
  expect(frame).not.toHaveBeenCalled();
});
