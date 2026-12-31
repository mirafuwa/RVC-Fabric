// @vitest-environment happy-dom
import { act } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { NoticeProvider, Notices } from "mirafuwa-ui";
import { I18nProvider } from "../i18n";
import { ensurePack } from "../i18n/dict";
import { mount, type Mounted } from "../test/dom";
import { useCommunityUnread } from "./useCommunityUnread";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

let mounted: Mounted | undefined;

function Harness({ activePage, onOpenInbox }: { activePage: string; onOpenInbox: () => void }) {
  const unread = useCommunityUnread({ activePage, onOpenInbox });
  return (
    <div>
      <span data-testid="total">{unread.total}</span>
      <button type="button" onClick={() => void unread.refresh()}>refresh</button>
    </div>
  );
}

beforeEach(async () => {
  vi.useFakeTimers();
  Object.assign(window, { __TAURI_INTERNALS__: {} });
  await ensurePack("en-US");
  invoke.mockReset().mockImplementation(async (command: string) => {
    if (command === "config_get") return { ui_locale: "en-US", ui_locale_picked: true };
    return { total: 0, reply: 0, mention: 0, like: 0, system: 0, signedIn: true };
  });
});

afterEach(() => {
  mounted?.unmount();
  mounted = undefined;
  vi.useRealTimers();
  vi.restoreAllMocks();
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
});

it("records baseline without toasting on launch, then notifies when unread increases off community tab", async () => {
  let count = 2;
  invoke.mockImplementation(async (command: string) => {
    if (command === "config_get") return { ui_locale: "en-US", ui_locale_picked: true };
    if (command === "community_unread_count") {
      return { total: count, reply: count, mention: 0, like: 0, system: 0, signedIn: true };
    }
    return {};
  });
  const onOpenInbox = vi.fn();

  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <Harness activePage="home" onOpenInbox={onOpenInbox} />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );

  await act(async () => {
    await vi.advanceTimersByTimeAsync(3_100);
  });
  expect(mounted.container.querySelector('[data-testid="total"]')?.textContent).toBe("2");
  expect(document.body.textContent).not.toContain("New community notifications");

  count = 4;
  await act(async () => {
    mounted!.container.querySelector("button")!.click();
    await Promise.resolve();
  });
  expect(mounted.container.querySelector('[data-testid="total"]')?.textContent).toBe("4");
  expect(document.body.textContent).toContain("New community notifications");

  const noticeText = [...document.body.querySelectorAll("*")].find(
    (el) => el.childElementCount === 0 && el.textContent === "New community notifications",
  ) as HTMLElement | undefined;
  expect(noticeText).toBeDefined();
  await act(async () => {
    noticeText!.click();
  });
  expect(onOpenInbox).toHaveBeenCalledTimes(1);
});
