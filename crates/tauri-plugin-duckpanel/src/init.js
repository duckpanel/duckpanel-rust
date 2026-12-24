(async () => {
  try {
    if (typeof window.requestAnimationFrame !== "function" ||
        typeof window.__TAURI_INTERNALS__?.invoke !== "function") return;
    const frame = () => new Promise(resolve => window.requestAnimationFrame(resolve));
    await frame();
    await frame();
    await window.__TAURI_INTERNALS__.invoke("plugin:duckpanel|painted");
  } catch {
    // Measurement must never interrupt the page.
  }
})();
