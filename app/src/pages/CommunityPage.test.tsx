// @vitest-environment happy-dom
import { act } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { NoticeProvider, Notices } from "mirafuwa-ui";
import { I18nProvider } from "../i18n";
import { ensurePack } from "../i18n/dict";
import { mount, tick, type Mounted } from "../test/dom";
import { CommunityPage } from "./CommunityPage";

const invoke = vi.hoisted(() => vi.fn());
const listeners = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, cb: (event: { payload: unknown }) => void) => {
    listeners.set(name, cb);
    return () => { listeners.delete(name); };
  },
}));
vi.mock("../components/ExtrasDialog", () => ({
  ExtrasPanel: () => <div data-testid="extras-panel">ExtrasPanel</div>,
}));

const guest = { signedIn: false, authorId: null, displayName: null, email: null, avatarUrl: null, offline: false };
const publisher = {
  signedIn: true,
  authorId: "publisher",
  displayName: "Test user",
  email: "user@example.test",
  avatarUrl: "https://api.mirafuwa.com/v1/community/site/avatars/u1",
  offline: false,
};

let mounted: Mounted | undefined;

beforeEach(async () => {
  listeners.clear();
  Object.assign(window, { __TAURI_INTERNALS__: {} });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
    x: 0,
    y: 64,
    left: 0,
    top: 64,
    right: 1000,
    bottom: 664,
    width: 1000,
    height: 600,
    toJSON: () => ({}),
  });
  await ensurePack("en-US");
  invoke.mockReset().mockImplementation(async (command: string) => {
    switch (command) {
      case "config_get": return { ui_locale: "en-US", ui_locale_picked: true };
      case "community_links": return { enabled: true, accountUrl: "https://id.mirafuwa.com/" };
      case "community_account_status":
      case "community_account_sign_out": return guest;
      case "community_account_sign_in": return publisher;
      case "community_webview_sync": return { ok: true, visible: true };
      default: return {};
    }
  });
});

afterEach(() => {
  mounted?.unmount();
  mounted = undefined;
  vi.restoreAllMocks();
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
});

function labelOf(node: Element) {
  const copy = node.cloneNode(true) as Element;
  copy.querySelectorAll("[aria-hidden]").forEach((part) => part.remove());
  return copy.textContent?.trim();
}

function button(label: string, scope: ParentNode) {
  const result = [...scope.querySelectorAll("button")].find((node) => labelOf(node) === label);
  if (!result) throw new Error("Missing button " + label);
  return result;
}

it("switches cleanly between embedded Community and Download models tabs", async () => {
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();

  expect(invoke).toHaveBeenCalledWith(
    "community_webview_sync",
    expect.objectContaining({ visible: true }),
  );
  const backBtn = mounted.container.querySelector<HTMLButtonElement>('button[aria-label="Back"]');
  expect(backBtn).not.toBeNull();
  await act(async () => backBtn!.click());
  expect(invoke).toHaveBeenCalledWith("community_webview_back");
  expect(mounted.container.querySelector('[data-testid="extras-panel"]')).toBeNull();

  const tabs = [...mounted.container.querySelectorAll<HTMLElement>('[role="tab"]')];
  const downloadsTab = tabs.find((n) => n.textContent?.includes("Download"));
  expect(downloadsTab).toBeDefined();
  await act(async () => downloadsTab!.click());
  await tick();

  expect(mounted.container.querySelector('[data-testid="extras-panel"]')).not.toBeNull();
  expect(invoke).toHaveBeenCalledWith(
    "community_webview_sync",
    expect.objectContaining({ visible: false }),
  );
});

it("hides the embedded child webview whenever a host overlay is open", async () => {
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage overlayOpen />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();

  const syncCalls = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
  expect(syncCalls.length).toBeGreaterThan(0);
  expect(syncCalls[syncCalls.length - 1][1]).toMatchObject({ visible: false });
});

it("supports desktop sign-in, avatar display, external account link, and inline sign-out", async () => {
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();

  await act(async () => button("Sign in", mounted!.container).click());
  expect(invoke).toHaveBeenCalledWith("community_account_sign_in");

  const accountBtn = mounted.container.querySelector<HTMLButtonElement>('button[aria-label="Manage account"]');
  expect(accountBtn).not.toBeNull();
  const avatarImg = accountBtn!.querySelector<HTMLImageElement>("img");
  expect(avatarImg?.getAttribute("src")).toBe(publisher.avatarUrl);
  expect(accountBtn!.querySelector('[title="Test user (user@example.test)"]')).not.toBeNull();

  await act(async () => accountBtn!.click());
  expect(invoke).toHaveBeenCalledWith("open_external", { url: "https://id.mirafuwa.com/" });

  await act(async () => button("Sign out", mounted!.container).click());
  await tick();
  expect(invoke).toHaveBeenCalledWith("community_account_sign_out");
  const syncCalls = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
  expect(syncCalls[syncCalls.length - 1][1]).toMatchObject({
    visible: true,
    forceReload: true,
    signOut: true,
  });
});

it("delegates embedded community-request-sign-in to desktop sign-in and hands off to next", async () => {
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();

  const handler = listeners.get("community-request-sign-in");
  expect(handler).toBeDefined();
  await act(async () => {
    handler!({ payload: { next: "/w/new?fromHost=1" } });
  });
  await tick();

  expect(invoke).toHaveBeenCalledWith("community_account_sign_in");
  const syncCalls = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
  expect(syncCalls[syncCalls.length - 1][1]).toMatchObject({
    visible: true,
    forceReload: true,
    path: "/w/new?fromHost=1",
    signOut: false,
  });
});

it("hides the child webview for a visible host dialog modal without hiding for non-modal menus", async () => {
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();
  invoke.mockClear();

  const menu = document.createElement("div");
  menu.setAttribute("role", "menu");
  await act(async () => {
    document.body.append(menu);
    await Promise.resolve();
  });
  const afterMenu = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
  expect(afterMenu.some(([, payload]) => (payload as { visible?: boolean })?.visible === false)).toBe(false);
  await act(async () => {
    menu.remove();
    await Promise.resolve();
  });

  const dialog = document.createElement("div");
  dialog.setAttribute("role", "dialog");
  try {
    await act(async () => {
      document.body.append(dialog);
      await Promise.resolve();
    });
    const syncCalls = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
    expect(syncCalls.length).toBeGreaterThan(0);
    expect(syncCalls[syncCalls.length - 1][1]).toMatchObject({ visible: false });
  } finally {
    await act(async () => {
      dialog.remove();
      await Promise.resolve();
    });
  }
});

it("shows the inbox button with unread count when signed in and opens /m on click", async () => {
  const onRefreshUnread = vi.fn();
  mounted = mount(
    <I18nProvider>
      <NoticeProvider>
        <CommunityPage unreadCount={120} onRefreshUnread={onRefreshUnread} />
        <Notices />
      </NoticeProvider>
    </I18nProvider>,
  );
  await tick();

  expect(mounted.container.querySelector('button[aria-label="Inbox"]')).toBeNull();

  await act(async () => button("Sign in", mounted!.container).click());
  await tick();
  expect(onRefreshUnread).toHaveBeenCalledTimes(1);

  const inboxBtn = mounted.container.querySelector<HTMLButtonElement>('button[aria-label="Inbox"]');
  expect(inboxBtn).not.toBeNull();
  expect(inboxBtn!.textContent).toContain("99+");

  await act(async () => inboxBtn!.click());
  await tick();
  const syncCalls = invoke.mock.calls.filter(([cmd]) => cmd === "community_webview_sync");
  expect(syncCalls[syncCalls.length - 1][1]).toMatchObject({
    visible: true,
    path: "/m",
  });
});
