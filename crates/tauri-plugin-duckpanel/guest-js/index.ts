import { invoke } from "@tauri-apps/api/core";

type Properties = Record<string, unknown>;
type Ttl = { months?: number; weeks?: number; days?: number };

export function track(event: string, props?: Properties, ttl?: Ttl): Promise<void> {
  return invoke("plugin:duckpanel|track", { event, props, ttl });
}

export function group(type: string, id: string | null, props?: Properties): Promise<void> {
  return invoke("plugin:duckpanel|group", { type, groupId: id, props });
}

export function identify(userId: string): Promise<void> {
  return invoke("plugin:duckpanel|identify", { userId });
}

export function register(props: Properties): Promise<void> {
  return invoke("plugin:duckpanel|register", { props });
}

export function setUserProperties(props: Properties): Promise<void> {
  return invoke("plugin:duckpanel|set_user_properties", { props });
}

export function setOnce(props: Properties): Promise<void> {
  return invoke("plugin:duckpanel|set_once", { props });
}

export function increment(name: string, by?: number): Promise<void> {
  return invoke("plugin:duckpanel|increment", { name, by });
}

export function reset(): Promise<void> {
  return invoke("plugin:duckpanel|reset");
}

export function optIn(): Promise<void> {
  return invoke("plugin:duckpanel|opt_in");
}

export function optOut(): Promise<void> {
  return invoke("plugin:duckpanel|opt_out");
}

export function hasOptedOut(): Promise<boolean> {
  return invoke("plugin:duckpanel|has_opted_out");
}

export function flush(): Promise<boolean> {
  return invoke("plugin:duckpanel|flush");
}

export type ErrorReport = {
  name: string;
  message: string;
  stack?: string;
  context?: Properties;
};

export function captureError(report: ErrorReport): Promise<void> {
  return invoke("plugin:duckpanel|capture_error", report);
}

async function forward(reason: unknown, fallback?: string): Promise<void> {
  try {
    const error = reason instanceof Error ? reason : undefined;
    await invoke("plugin:duckpanel|capture_error", {
      unhandled: true,
      name: error?.name || "Error",
      message: error?.message ?? fallback ?? String(reason),
      stack: error?.stack,
      context: {},
    });
  } catch {
    // A failed report must never trigger another unhandled rejection.
  }
}

function onError(event: ErrorEvent): void {
  void forward(event.error, event.message);
}

function onRejection(event: PromiseRejectionEvent): void {
  void forward(event.reason);
}

/** Stable listener identities make repeated installation idempotent. */
export function captureErrors(): void {
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
}

export function time(name: string): Promise<void> {
  return invoke("plugin:duckpanel|time", { name });
}

export function timeEnd(name: string, props?: Properties): Promise<void> {
  return invoke("plugin:duckpanel|time_end", { name, props });
}

export function routeName(route: string): Promise<string> {
  return invoke("plugin:duckpanel|route_name", { route });
}

async function measureScreen(command: string, args: Properties): Promise<void> {
  try {
    const start = performance.now();
    await invoke(command, args);
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => {
        void invoke("plugin:duckpanel|screen_load", {
          duration_ms: performance.now() - start,
        }).catch(() => {});
      });
    }
  } catch {
    // A failed measurement must not interrupt navigation.
  }
}

export function screen(name: string): Promise<void> {
  if (!name) return Promise.resolve();
  return measureScreen("plugin:duckpanel|screen", { name });
}

export function route(path: string): Promise<void> {
  return measureScreen("plugin:duckpanel|route", { path });
}
