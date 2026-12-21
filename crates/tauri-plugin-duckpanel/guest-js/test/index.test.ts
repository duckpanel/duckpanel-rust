import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, test } from "vitest";
import { track } from "../index";

afterEach(clearMocks);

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
    [command, { name: error.name, message: error.message, stack: error.stack, context: {} }],
    [command, { name: reason.name, message: reason.message, stack: reason.stack, context: {} }],
    [command, { name: "Error", message: "offline", context: {} }],
  ]);
});
