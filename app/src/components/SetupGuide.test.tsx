// @vitest-environment happy-dom
/**
 * 新手引导打开时直接进入第一步，不再由旧版 QQ 群反馈须知拦截。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { mount, tick, type Mounted } from "../test/dom";

const tauri = vi.hoisted(() => ({
  invoke: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: tauri.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

import { SetupGuide } from "./SetupGuide";
import { t } from "../i18n/t";

const mounts: Mounted[] = [];

function guide() {
  return (
    <SetupGuide
      open
      step="cable"
      onStep={() => {}}
      onMinimize={() => {}}
      onFinish={() => {}}
      workerAlive={false}
      devicesBusy={false}
      onReloadDevices={() => {}}
      running={false}
      starting={false}
      onToggleRun={() => {}}
      onNavigate={() => {}}
    />
  );
}

describe("SetupGuide", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    tauri.invoke.mockReset();
    tauri.invoke.mockImplementation(async () => ({}));
  });

  afterEach(() => {
    while (mounts.length) mounts.pop()?.unmount();
    vi.useRealTimers();
  });

  it("opens directly to the first guide step without a QQ feedback gate", async () => {
    const m = mount(guide());
    mounts.push(m);
    await tick();
    await tick();
    const doc = m.container.ownerDocument;
    expect(doc.body.textContent).toContain(t("s.guide.title"));
    expect(doc.body.textContent).toContain(t("s.guide.cable.title"));
  });
});
