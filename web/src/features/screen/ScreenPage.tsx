// The host's own screen, seen and worked with touch: live video from negi itself, or the
// host's screen sharing (VNC) when video cannot be had.

import { ArrowClockwiseIcon, BroadcastIcon, CornersOutIcon, FilmStripIcon, SquaresFourIcon, DesktopIcon, PlugsConnectedIcon, PlugsIcon, CaretLeftIcon, EyeIcon, EyeSlashIcon, HandPointingIcon, HandsClappingIcon, LockSimpleIcon, UserIcon, WarningCircleIcon } from "@phosphor-icons/react";
import { useNavigate } from "@tanstack/react-router";
import { type FormEvent, useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { ConfirmButton } from "@/components/Confirm";
import { Input } from "@/components/ui/input";
import { Pose } from "@/components/State";
import { Switch } from "@/components/Switch";
import { Tip } from "@/components/Tip";
import { outdated } from "@/connection/link";
import { useApp } from "@/lib/store";
import { repeats } from "@/lib/repeat";
import { cn } from "@/lib/utils";
import macCursor from "@/assets/art/cursor.webp";
import { KeyboardMenu } from "@/components/KeyboardMenu";
import { SoftKeys } from "@/components/SoftKeys";
import { attach, type Host } from "./trackpad";
import { canDecode, type VideoAnswer, VideoViewer } from "./video";

const KEY = "flex h-ctl min-w-ctl shrink-0 land:size-ctl land:min-w-0 land:rounded-full land:px-0 items-center justify-center gap-1 rounded-sm px-3 font-mono text-sm font-bold";

// `account`: live video asks for the Mac's password of that account, once per device.
type Phase = { is: "connecting" } | { is: "asking"; wants: string[]; wrong?: boolean; account?: string; problem?: string } | { is: "showing" } | { is: "ended"; why: string };

interface Viewer {
  viewOnly: boolean;
  sendKey(keysym: number, code: string | null, down?: boolean): void;
  sendCredentials(credentials: Record<string, string>): void;
  disconnect(): void;
}

// Keys as X11 names them, which is what screen sharing speaks. On a Mac's screen sharing
// Super is Command and Alt is Option.
const SYM = { esc: 0xff1b, tab: 0xff09, enter: 0xff0d, back: 0xff08, left: 0xff51, up: 0xff52, right: 0xff53, down: 0xff54 };
const MODS = [
  { id: "ctrl", word: "ctrl", sign: "⌃", sym: 0xffe3 },
  { id: "opt", word: "opt", sign: "⌥", sym: 0xffe9 },
  { id: "cmd", word: "cmd", sign: "⌘", sym: 0xffeb },
  { id: "shift", word: "shift", sign: "⇧", sym: 0xffe1 },
] as const;
type ModId = (typeof MODS)[number]["id"];

/** The keysym of one typed character: itself for Latin-1, its code point marked as Unicode otherwise. */
const symOf = (char: string) => {
  const point = char.codePointAt(0) ?? 0;
  return point < 0x100 ? point : 0x01000000 + point;
};

/** What the host's screen sharing was last told, for coming back to the screen without asking. */
let remembered: Record<string, string> | null = null;

// Kept across reloads only as the server sealed it, for this device alone.
const KEPT = "negi.screen-login";
const kept = {
  get: () => {
    try {
      return localStorage.getItem(KEPT) ?? undefined;
    } catch {
      return undefined;
    }
  },
  set: (sealed: string) => {
    try {
      localStorage.setItem(KEPT, sealed);
    } catch {
      // Private browsing: it is asked for again next time.
    }
  },
  drop: () => {
    try {
      localStorage.removeItem(KEPT);
    } catch {
      // Nothing was kept.
    }
  },
};

async function keep(login: Record<string, string>) {
  const token = useApp.getState().token;
  const response = await fetch("/api/screen/seal", { method: "POST", headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, body: JSON.stringify(login) });
  const body = (await response.json().catch(() => ({}))) as { sealed?: string };
  if (response.ok && body.sealed) kept.set(body.sealed);
}

/** What the page says after the Disconnect button. */
const STOPPED = "You disconnected. Nothing is shared until you connect again.";

/** How wide the video is sent: sharp enough to zoom into on a phone, light on the link. */
const VIDEO_WIDTH = 1280;

/** How long the page may be out of sight before it lets go of the screen. */
const HIDDEN_MS = 20_000;

/** How many times in a row a lost connection is taken up again by itself. */
const RETRIES = 3;

/** Which way this phone wants the picture: "video" (when it can) or "vnc". */
const PREFER = "negi.screen.via";

export function ScreenPage() {
  const navigate = useNavigate();
  const mac = useApp((s) => s.os === "macos");
  const macHost = useRef(mac);
  useEffect(() => {
    macHost.current = mac;
  }, [mac]);
  const openSheet = useApp((s) => s.openSheet);
  const stage = useRef<HTMLDivElement>(null);
  const viewer = useRef<Viewer | null>(null);
  const [phase, setPhase] = useState<Phase>({ is: "connecting" });
  const [touch, setTouch] = useState(true);
  // Multi-finger gestures: two to scroll, zoom and right click, three to swipe. Off, only one finger works.
  const [gestures, setGestures] = useState(true);
  const gesturing = useRef(gestures);
  useEffect(() => {
    gesturing.current = gestures;
  }, [gestures]);
  // Counted up to connect again after a wrong password or a lost connection.
  const [attempt, setAttempt] = useState(0);
  const retries = useRef(0);
  // Hung up on purpose: nothing connects again until asked.
  const stopped = useRef(false);
  // The Mac's own cursor, once it has sent one; until then the drawn arrow stands in.
  const cursor = useRef<HTMLCanvasElement>(null);
  const [native, setNative] = useState(false);
  // The computer draws its real cursor into the video (Linux): the page's arrow then shows
  // only while a finger moves it, ahead of the picture, and the real one at rest.
  const [painted, setPainted] = useState(false);
  // The picture alone across the whole display; Safari on an iPhone has no such thing.
  const screenBox = useRef<HTMLDivElement>(null);
  const canFill = typeof document !== "undefined" && document.fullscreenEnabled;
  const [filling, setFilling] = useState(false);
  useEffect(() => {
    const changed = () => setFilling(!!screenBox.current && document.fullscreenElement === screenBox.current);
    document.addEventListener("fullscreenchange", changed);
    return () => document.removeEventListener("fullscreenchange", changed);
  }, []);
  // The login just typed is to be kept once the host has accepted it.
  const keeping = useRef(false);
  const [remember, setRemember] = useState(true);
  // Why video or control is missing, when the Mac's permissions are the reason.
  const [note, setNote] = useState("");
  // How the picture comes: negi's own live video, or Screen Sharing (VNC) when video is refused.
  const [via, setVia] = useState<"video" | "vnc" | null>(null);
  // The server's middle round trip for a picture over the last five seconds, on video; on
  // VNC, which carries no such count, the time a tiny request takes there and back.
  const [trip, setTrip] = useState<number | null>(null);
  // Screen sharing for the next connection only, after video failed to start.
  const skipVideo = useRef(false);
  // The way this phone asked for: live video when it can be had, or always screen sharing.
  // Kept on the phone so the two can be compared on the same link.
  const [prefer, setPrefer] = useState<"video" | "vnc">(() => (localStorage.getItem(PREFER) === "vnc" ? "vnc" : "video"));
  const preferring = useRef(prefer);

  useEffect(() => {
    const target = stage.current;
    const token = useApp.getState().token;
    if (!target || !token) return;
    let live = true;
    let socket: WebSocket | null = null;
    let answered = false;
    const videoMode = preferring.current === "video" && !skipVideo.current && canDecode();
    skipVideo.current = false;
    const open = (RFB?: typeof import("@novnc/novnc").default) => {
      if (!live) return;
      const opened = (socket = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/screen`));
      opened.binaryType = "arraybuffer";
      opened.onopen = () => opened.send(JSON.stringify(videoMode ? { token, mode: "video", width: VIDEO_WIDTH, acks: true, cursor: true } : { token, sealed: kept.get() }));
      // An error after the server has answered is the close that follows its answer.
      opened.onerror = () => live && !answered && setPhase({ is: "ended", why: "negi could not reach the screen." });
      connect(opened, RFB);
    };
    const dropped = () => {
      if (!live || asleep.current || stopped.current) return;
      // Signed in before, or on video: a dropped line (the phone asleep, the server restarted) is picked up again.
      if ((remembered || videoMode) && retries.current < RETRIES) {
        retries.current += 1;
        setPhase({ is: "connecting" });
        window.setTimeout(() => live && setAttempt((n) => n + 1), 600 * retries.current);
        return;
      }
      setPhase((p) => (p.is === "asking" && p.wrong ? p : { is: "ended", why: "The connection to your screen dropped." }));
    };
    const connect = (socket: WebSocket, RFB?: typeof import("@novnc/novnc").default) => {
    // The server's first word says whether the screen can be had, and how.
    socket.onmessage = (first) => {
      answered = true;
      const answer = JSON.parse(String(first.data)) as VideoAnswer & { login?: Record<string, string> | null };
      if (answer.login && !remembered) remembered = answer.login;
      if (outdated(answer.build)) return;
      if (answer.video === false) {
        // Screen sharing for this connection only: the next one tries video again. Kept for
        // the page's life, a refusal outlived the permission being given, and an installed
        // app on a phone, which seldom reloads, stayed on slower screen sharing for good.
        socket.close();
        skipVideo.current = true;
        setNote(
          answer.error?.includes("record")
            ? "Screen Recording is off, so this is VNC."
            : answer.error?.includes("two devices")
              ? "Video is open on 2 other devices, so this is VNC."
              : "Video didn't start, so this is VNC.",
        );
        return live && setAttempt((n) => n + 1);
      }
      if (answer.password !== undefined) {
        socket.close();
        return live && setPhase({ is: "asking", wants: ["password"], account: answer.password });
      }
      if (answer.ok && answer.video) {
        retries.current = 0;
        setNote(
          answer.input === false
            ? mac
              ? "Accessibility is off, so you can only look."
              : "Control is not available, so you can only look."
            : "",
        );
        viewer.current = new VideoViewer(target, socket, answer.video, dropped);
        setPainted(answer.cursor === true);
        setVia("video");
        setTrip(null);
        // The server says so the moment control is allowed; the note goes without a reconnect.
        socket.addEventListener("message", (e) => {
          if (typeof e.data !== "string") return;
          const said = JSON.parse(e.data) as { input?: boolean; trip?: number; replaced?: boolean };
          // Opened again on this device, in another tab: this one lets go rather than take the
          // screen back, which had the two trade it every second.
          if (said.replaced) {
            stopped.current = true;
            return live && setPhase({ is: "ended", why: "The screen is open in another tab." });
          }
          if (said.input) setNote("");
          if (typeof said.trip === "number") setTrip(said.trip);
        });
        setPhase({ is: "showing" });
        return;
      }
      if (!answer.ok || !RFB) {
        socket.close();
        const off = answer.error === "screen sharing is off";
        return live && setPhase({ is: "ended", why: off ? `Screen sharing is off. Turn it on in System Settings, General, Sharing${mac ? " on your Mac" : ""}.` : (answer.error ?? "Refused.") });
      }
      const rfb = new RFB(target, socket);
      setPainted(false);
      rfb.scaleViewport = true;
      // Over a tailnet to a phone, a quick picture matters more than a fine one.
      rfb.qualityLevel = 3;
      rfb.compressionLevel = 6;
      rfb.background = "transparent";
      rfb.addEventListener("credentialsrequired", (e) => {
        if (remembered) rfb.sendCredentials(remembered);
        else setPhase({ is: "asking", wants: (e as CustomEvent<{ types: string[] }>).detail.types });
      });
      rfb.addEventListener("connect", () => {
        retries.current = 0;
        if (keeping.current && remembered) void keep(remembered);
        keeping.current = false;
        setVia("vnc");
        setTrip(null);
        setPhase({ is: "showing" });
      });
      rfb.addEventListener("securityfailure", () => {
        remembered = null;
        kept.drop();
        setPhase({ is: "asking", wants: ["username", "password"], wrong: true });
      });
      rfb.addEventListener("disconnect", dropped);
      // The Mac sends its cursor's shape apart from the picture; it is drawn at the pointer,
      // hot spot on the point.
      const own = (rfb as unknown as { _updateCursor: (rgba: Uint8Array, hx: number, hy: number, w: number, h: number) => void })._updateCursor.bind(rfb);
      (rfb as unknown as { _updateCursor: typeof own })._updateCursor = (rgba, hx, hy, w, h) => {
        own(rgba, hx, hy, w, h);
        const canvas = cursor.current;
        if (!canvas || !w || !h) return;
        canvas.width = w;
        canvas.height = h;
        canvas.getContext("2d")?.putImageData(new ImageData(new Uint8ClampedArray(rgba), w, h), 0, 0);
        canvas.style.setProperty("--w", String(w));
        canvas.style.setProperty("--h", String(h));
        canvas.style.setProperty("--hx", String(hx));
        canvas.style.setProperty("--hy", String(hy));
        // A phone shows the Mac's screen a few times smaller; the cursor is never drawn under 22 px.
        canvas.style.setProperty("--side", String(Math.max(w, h)));
        setNative(true);
      };
      viewer.current = rfb;
    };
    };
    // Screen sharing's client is loaded before the socket opens: its server speaks right after the ok.
    if (videoMode) open();
    else void import("@novnc/novnc").then(({ default: RFB }) => open(RFB));
    return () => {
      live = false;
      viewer.current?.disconnect();
      viewer.current = null;
      socket?.close();
    };
  }, [attempt, mac]);

  // A phone put away with this page open must not leave the screen shared: hidden for a
  // while, it hangs up, and coming back connects again.
  const asleep = useRef(false);
  const hangUp = () => {
    stopped.current = true;
    viewer.current?.disconnect();
    setPhase({ is: "ended", why: STOPPED });
  };
  useEffect(() => {
    let timer = 0;
    const changed = () => {
      clearTimeout(timer);
      if (document.hidden) {
        timer = window.setTimeout(() => {
          asleep.current = true;
          viewer.current?.disconnect();
        }, HIDDEN_MS);
      } else if (asleep.current && !stopped.current) {
        asleep.current = false;
        retries.current = 0;
        setPhase({ is: "connecting" });
        setAttempt((n) => n + 1);
      }
    };
    document.addEventListener("visibilitychange", changed);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", changed);
    };
  }, []);

  // Touch works the screen as a trackpad. Looking only, the same gestures move the pointer
  // and zoom here, and nothing is sent.
  const pad = useRef<HTMLDivElement>(null);
  const pointer = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (phase.is !== "showing" || via !== "vnc") return;
    let live = true;
    const ping = async () => {
      const sent = performance.now();
      try {
        await fetch("/api/health", { cache: "no-store" });
        if (live) setTrip(Math.round(performance.now() - sent));
      } catch {
        // A missed ping leaves the last number; the screen says itself when the link drops.
      }
    };
    void ping();
    const every = window.setInterval(() => void ping(), 3000);
    return () => {
      live = false;
      clearInterval(every);
    };
  }, [phase.is, via]);
  // While a finger moves the pointer, and half a second after: the page's arrow leads the
  // picture then, and gives way to the real cursor in it at rest.
  useEffect(() => {
    const [area, mark] = [pad.current, pointer.current];
    if (!area || !mark) return;
    let resting = 0;
    const moving = () => {
      clearTimeout(resting);
      mark.dataset.moving = "";
    };
    const rest = () => {
      clearTimeout(resting);
      resting = window.setTimeout(() => delete mark.dataset.moving, 500);
    };
    area.addEventListener("touchmove", moving, { passive: true });
    area.addEventListener("touchend", rest);
    area.addEventListener("touchcancel", rest);
    return () => {
      clearTimeout(resting);
      area.removeEventListener("touchmove", moving);
      area.removeEventListener("touchend", rest);
      area.removeEventListener("touchcancel", rest);
    };
  }, []);
  const touching = useRef(touch);
  // The mouse taken in by a click, until Esc gives it back.
  const [captured, setCaptured] = useState(false);
  // When it was given back: the Esc that did it may reach the page just after.
  const releasedAt = useRef(0);
  // The reminder of the way out shows for a moment after the mouse is taken in.
  const [reminding, setReminding] = useState(false);
  const capturing = useRef(false);
  const lockedChanged = useCallback((on: boolean) => {
    capturing.current = on;
    setCaptured(on);
    setReminding(on);
    if (!on) releasedAt.current = performance.now();
  }, []);
  useEffect(() => {
    if (!reminding) return;
    const t = setTimeout(() => setReminding(false), 3000);
    return () => clearTimeout(t);
  }, [reminding]);
  const mouse = typeof matchMedia !== "undefined" && matchMedia("(pointer: fine)").matches;
  useEffect(() => {
    touching.current = touch;
  }, [touch]);
  const showing = phase.is === "showing";
  useEffect(() => {
    if (!showing || !pad.current || !stage.current || !pointer.current) return;
    const trackpad = attach(pad.current, stage.current, pointer.current, () => viewer.current as unknown as Host | null, () => touching.current, () => gesturing.current, (way) => {
      // The host's own shortcuts for these: Control with an arrow on a Mac (Spaces, Mission
      // Control); Super, Control and an arrow elsewhere, where Control with an arrow moves by word.
      const rfb = viewer.current;
      if (!rfb) return;
      const mods = macHost.current ? [0xffe3] : [0xffeb, 0xffe3];
      for (const m of mods) rfb.sendKey(m, null, true);
      rfb.sendKey(SYM[way], null);
      for (const m of [...mods].reverse()) rfb.sendKey(m, null, false);
    }, lockedChanged);
    return () => trackpad.detach();
  }, [showing, lockedChanged]);

  // Modifiers latch: held down on the host from the press until the next key has gone.
  const [held, setHeld] = useState<ModId[]>([]);
  const toggle = (id: ModId) => {
    const mod = MODS.find((m) => m.id === id);
    if (!mod) return;
    const on = !held.includes(id);
    viewer.current?.sendKey(mod.sym, null, on);
    setHeld(on ? [...held, id] : held.filter((h) => h !== id));
  };
  const key = (sym: number) => {
    viewer.current?.sendKey(sym, null);
    for (const id of held) viewer.current?.sendKey(MODS.find((m) => m.id === id)?.sym ?? 0, null, false);
    if (held.length) setHeld([]);
  };

  // A real keyboard, at a desk or attached to the phone: every key goes through as it is
  // pressed and released, modifiers included, so the host's own shortcuts work.
  useEffect(() => {
    if (!showing) return;
    const NAMED: Record<string, number> = {
      Control: 0xffe3, Alt: 0xffe9, Meta: 0xffeb, Shift: 0xffe1, Escape: SYM.esc, Tab: SYM.tab, Enter: SYM.enter, Backspace: SYM.back,
      ArrowLeft: SYM.left, ArrowUp: SYM.up, ArrowRight: SYM.right, ArrowDown: SYM.down, Delete: 0xffff, Home: 0xff50, End: 0xff57, PageUp: 0xff55, PageDown: 0xff56, " ": 0x20,
    };
    const symFor = (e: KeyboardEvent) => {
      if (NAMED[e.key]) return NAMED[e.key];
      // With Option held a Mac reports the composed character; the key itself is in `code`.
      if (/^Key[A-Z]$/.test(e.code)) return (e.shiftKey ? e.code[3] : e.code[3].toLowerCase()).charCodeAt(0);
      if (/^Digit\d$/.test(e.code) && !e.shiftKey) return e.code.charCodeAt(5);
      return e.key.length === 1 ? symOf(e.key) : null;
    };
    // Some keyboards report a modifier only as a flag on the key it changes, never as a
    // press of its own. Those are pressed on the host around that key.
    const FLAGS = [
      ["ctrlKey", 0xffe3],
      ["altKey", 0xffe9],
      ["metaKey", 0xffeb],
      ["shiftKey", 0xffe1],
    ] as const;
    const held = new Set<number>();
    const lent = new Map<number, number[]>();
    const pass = (down: boolean) => (e: KeyboardEvent) => {
      // The unseen field has the phone's own keyboard; that is handled as typed text.
      if (!touching.current || e.target === typist.current || e.isComposing) return;
      const sym = symFor(e);
      const rfb = viewer.current;
      if (sym === null || !rfb) return;
      // Esc gives the mouse back; it is not the host's while the mouse is taken in.
      if (e.key === "Escape" && (capturing.current || performance.now() - releasedAt.current < 500)) return;
      e.preventDefault();
      if (FLAGS.some(([, mod]) => mod === sym)) {
        if (down) held.add(sym);
        else held.delete(sym);
        rfb.sendKey(sym, null, down);
        return;
      }
      if (down) {
        const extra = FLAGS.filter(([flag, mod]) => e[flag] && !held.has(mod)).map(([, mod]) => mod);
        for (const mod of extra) rfb.sendKey(mod, null, true);
        lent.set(sym, [...(lent.get(sym) ?? []), ...extra]);
        rfb.sendKey(sym, null, true);
      } else {
        rfb.sendKey(sym, null, false);
        for (const mod of lent.get(sym) ?? []) rfb.sendKey(mod, null, false);
        lent.delete(sym);
      }
    };
    const [down, up] = [pass(true), pass(false)];
    addEventListener("keydown", down);
    addEventListener("keyup", up);
    return () => {
      removeEventListener("keydown", down);
      removeEventListener("keyup", up);
    };
  }, [showing]);

  // The phone's keyboard, through a field that is not seen and always holds one invisible
  // character, so that a Backspace on nothing is still heard.
  const typist = useRef<HTMLTextAreaElement>(null);
  const [typing, setTyping] = useState(false);
  // Our own keyboard, under the screen, for when the phone's would cover what is typed on.
  const [soft, setSoft] = useState(false);
  const [reveal, setReveal] = useState(false);
  const typed = (field: HTMLTextAreaElement) => {
    const value = field.value;
    field.value = "\u200b";
    if (value.length < 1) return key(SYM.back);
    for (const char of value.replace("\u200b", "")) key(char === "\n" ? SYM.enter : symOf(char));
  };

  // Live video: the computer checks its own password, and lets this phone in from then on.
  const [proving, setProving] = useState(false);
  const prove = async (account: string, password: string) => {
    setProving(true);
    const response = await fetch("/api/screen/verify", { method: "POST", headers: { Authorization: `Bearer ${useApp.getState().token}`, "Content-Type": "application/json" }, body: JSON.stringify({ password }) }).catch(() => null);
    setProving(false);
    if (response?.ok) {
      setPhase({ is: "connecting" });
      return setAttempt((n) => n + 1);
    }
    const body = (await response?.json().catch(() => ({}))) as { error?: string } | undefined;
    setPhase({ is: "asking", wants: ["password"], account, wrong: response?.status === 403, problem: response?.status === 403 ? undefined : (body?.error ?? "negi could not reach your Mac") });
  };

  const signIn = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const form = new FormData(e.currentTarget);
    if (phase.is === "asking" && phase.account !== undefined) return void prove(phase.account, String(form.get("password") ?? ""));
    const given = { username: String(form.get("username") ?? ""), password: String(form.get("password") ?? "") };
    remembered = given;
    keeping.current = remember;
    // After a refusal the server has hung up; connect again and answer when it asks.
    if (phase.is === "asking" && phase.wrong) {
      pending.current = given;
      setPhase({ is: "connecting" });
      setAttempt((n) => n + 1);
    } else {
      viewer.current?.sendCredentials(given);
      setPhase({ is: "connecting" });
    }
  };
  const pending = useRef<Record<string, string> | null>(null);
  useEffect(() => {
    if (phase.is === "asking" && !phase.wrong && pending.current) {
      viewer.current?.sendCredentials(pending.current);
      pending.current = null;
    }
  }, [phase]);

  return (
    <main className="flex h-full flex-col gap-3 pt-[max(12px,var(--safe-top))] pr-[max(12px,env(safe-area-inset-right))] pb-[max(12px,env(safe-area-inset-bottom))] pl-[max(12px,env(safe-area-inset-left))] land:grid land:grid-cols-[auto_minmax(0,1fr)_auto] land:grid-rows-[minmax(0,1fr)_auto] land:gap-2 land:pt-2 land:pb-[max(8px,env(safe-area-inset-bottom))]">
      <header className="flex shrink-0 items-center gap-2 land:row-span-2 land:flex-col">
        <Button variant="soft" size="icon" aria-label="Back to sessions" onClick={() => navigate({ to: "/" })}>
          <CaretLeftIcon weight="bold" size={20} />
        </Button>
        <div className="min-w-0 flex-1 px-1 land:sr-only">
          <h1 className="truncate text-lg font-semibold">{mac ? "Your Mac's screen" : "Your computer's screen"}</h1>
          {phase.is === "showing" && via && <Via via={via} trip={trip} className="text-xs" />}
        </div>
        {phase.is === "showing" && (
          <Tip label="Disconnect" hint="Stop sharing the screen" side="bottom">
            <ConfirmButton variant="soft" size="icon" aria-label="Disconnect" confirmLabel="Tap to disconnect" tone="danger" onConfirm={hangUp}>
              <PlugsIcon weight="bold" size={20} />
            </ConfirmButton>
          </Tip>
        )}
        {phase.is === "showing" && (
          <Tip label={prefer === "video" ? "Live video" : "Screen sharing"} hint={prefer === "video" ? "Press for screen sharing (VNC)" : "Press for live video"} side="bottom">
            <Button
              variant="soft"
              size="icon"
              aria-label={prefer === "video" ? "Use screen sharing instead" : "Use live video instead"}
              onClick={() => {
                const next = prefer === "video" ? "vnc" : "video";
                localStorage.setItem(PREFER, next);
                preferring.current = next;
                setPrefer(next);
                retries.current = 0;
                setPhase({ is: "connecting" });
                setAttempt((n) => n + 1);
              }}
            >
              {prefer === "video" ? <FilmStripIcon weight="fill" size={20} /> : <SquaresFourIcon weight="fill" size={20} />}
            </Button>
          </Tip>
        )}
        {phase.is === "showing" && (
          <Tip label={gestures ? "Gestures on" : "Gestures off"} hint={gestures ? "Two fingers scroll, zoom, right click; three swipe" : "One finger only"} side="bottom">
            <Button variant="soft" size="icon" aria-pressed={gestures} aria-label={gestures ? "Turn gestures off" : "Turn gestures on"} onClick={() => setGestures(!gestures)}>
              <HandsClappingIcon weight={gestures ? "fill" : "regular"} size={20} />
            </Button>
          </Tip>
        )}
        {phase.is === "showing" && (
          <Tip label={touch ? "Touch controls it" : "Looking only"} hint="Press to switch" side="bottom">
            <Button variant="soft" size="icon" aria-pressed={touch} aria-label={touch ? "Stop controlling, only look" : "Control with touch"} onClick={() => setTouch(!touch)}>
              {touch ? <HandPointingIcon weight="fill" size={20} /> : <EyeIcon weight="fill" size={20} />}
            </Button>
          </Tip>
        )}
        {phase.is === "showing" && canFill && (
          <Tip label="Full screen" hint="Esc to leave" side="bottom">
            <Button variant="soft" size="icon" aria-label="Full screen" onClick={() => void screenBox.current?.requestFullscreen().catch(() => {})}>
              <CornersOutIcon weight="bold" size={20} />
            </Button>
          </Tip>
        )}
        {phase.is === "showing" && via && (
          <Via via={via} trip={trip} compact className="hidden text-[11px] land:mt-auto land:flex land:flex-col land:gap-0.5" />
        )}
      </header>
      {note && (phase.is === "showing" || phase.is === "ended") && (
        <p role="status" className="flex shrink-0 items-start gap-1.5 px-1 text-sm text-muted-foreground land:relative land:z-20 land:col-start-2 land:row-start-1 land:m-2 land:self-start land:justify-self-center land:rounded-md land:bg-popover/95 land:px-3 land:py-1.5 land:text-xs land:text-popover-foreground land:shadow-sm">
          <WarningCircleIcon weight="fill" size={16} className="mt-0.5 shrink-0" />
          <span className="min-w-0 flex-1">
            {note}
            {mac && note.includes(" is off") && (
              <>
                {" "}
                <button type="button" onClick={() => openSheet({ kind: "access" })} className="font-semibold text-foreground underline underline-offset-2">
                  Fix
                </button>
              </>
            )}
          </span>
        </p>
      )}
      <div ref={screenBox} className={cn("relative min-h-0 flex-1 overflow-hidden rounded-lg land:col-start-2 land:row-start-1 [&:fullscreen]:rounded-none [&:fullscreen]:bg-black", phase.is !== "showing" && "bg-term")}>
        <div ref={stage} className="pointer-events-none absolute inset-0">
          <div ref={pointer} hidden className="group/pointer absolute top-0 left-0 z-10 size-0">
            {/* Sized in the screen's own pixels, but never under 22 px, and kept that size while
                zoomed; scaled about the hot spot, which stays on the point. */}
            <span aria-hidden className={cn("absolute top-0 left-0 block origin-top-left scale-(--unzoom)", !native && "hidden")}>
              <canvas
                ref={cursor}
                className="absolute block max-w-none"
                style={{ "--k": "max(var(--scale), calc(22 / var(--side)))", width: "calc(var(--w) * var(--k) * 1px)", height: "calc(var(--h) * var(--k) * 1px)", left: "calc(var(--hx) * var(--k) * -1px)", top: "calc(var(--hy) * var(--k) * -1px)" } as React.CSSProperties}
              />
            </span>
            {/* The owner's own arrow (Mousecape) until the Mac sends its cursor, and over video: sized
                as a Mac cursor in the picture (28 of its pixels), zooming with it, never under 10 px. */}
            <span aria-hidden className={cn("mac-cursor block origin-top-right", native && "hidden", painted && "opacity-0 transition-opacity duration-300 group-data-moving/pointer:opacity-100 group-data-moving/pointer:duration-0")} style={{ backgroundImage: `url(${macCursor})`, scale: "max(calc(10 / 28 * var(--unzoom)), var(--scale))" }} />
          </div>
        </div>
        {filling && phase.is === "showing" && via && (
          <Via via={via} trip={trip} dark className="pointer-events-none absolute top-3 right-3 z-20 rounded-full bg-black/55 px-2.5 py-1 text-xs shadow-sm backdrop-blur-md" />
        )}
        {/* What the fingers touch: the screen itself takes no touches, they are read here as a trackpad's. */}
        <div ref={pad} aria-label="Trackpad" className={cn("absolute inset-0 touch-none", mouse && showing && !captured && "cursor-pointer")} />
        {mouse && showing && (!captured || reminding) && (
          <p role="status" className="pointer-events-none absolute bottom-3 left-1/2 -translate-x-1/2 rounded-md bg-popover/90 px-2.5 py-1 text-xs text-popover-foreground shadow-sm">
            {captured ? (
              <>Your mouse is the {mac ? "Mac" : "computer"}'s. <kbd className="font-mono">Esc</kbd> to let go</>
            ) : (
              `Click the screen to use your mouse on the ${mac ? "Mac" : "computer"}`
            )}
          </p>
        )}
        {phase.is === "connecting" && (
          <p role="status" className="absolute inset-0 grid place-content-center justify-items-center gap-1 text-sm font-medium text-[#8a93b8]">
            <Pose art="loading" className="size-[120px]" />
            {mac ? "Reaching your Mac" : "Reaching your computer"}
          </p>
        )}
        {phase.is === "ended" && (
          <div className="absolute inset-0 m-auto grid h-fit w-[min(340px,calc(100%-32px))] justify-items-center gap-3 rounded-lg bg-popover px-5 pt-4 pb-5 text-center text-popover-foreground shadow-[0_24px_80px_rgb(0_0_0/0.3)]">
            <Pose art={phase.why.includes("off") ? "toggle" : "unplugged"} className="size-[112px]" />
            <div className="grid gap-1">
              <p className="text-lg font-semibold">{phase.why.includes("off") ? "Screen sharing is off" : "Disconnected"}</p>
              <p className="text-sm text-balance text-muted-foreground">{phase.why}</p>
            </div>
            <Button className="w-full" onClick={() => (stopped.current = false, retries.current = 0, setPhase({ is: "connecting" }), setAttempt((n) => n + 1))}>
              {phase.why === STOPPED ? <PlugsConnectedIcon weight="bold" size={18} /> : <ArrowClockwiseIcon weight="bold" size={18} />}
              {phase.why === STOPPED ? "Connect" : "Reconnect"}
            </Button>
            {mac && phase.why.includes("Sharing") && (
              <Button variant="soft" className="w-full" onClick={() => openSheet({ kind: "access" })}>
                Fix
              </Button>
            )}
            {remembered && (
              <button
                type="button"
                className="text-sm font-medium text-muted-foreground hover:text-foreground"
                onClick={() => {
                  remembered = null;
                  kept.drop();
                  stopped.current = false;
                  retries.current = 0;
                  setPhase({ is: "connecting" });
                  setAttempt((n) => n + 1);
                }}
              >
                Sign in with another account
              </button>
            )}
          </div>
        )}
        {phase.is === "asking" && (
          <form onSubmit={signIn} className="absolute inset-0 m-auto grid h-fit w-[min(340px,calc(100%-32px))] justify-items-center gap-3 rounded-lg bg-popover px-5 pt-4 pb-5 text-popover-foreground shadow-[0_24px_80px_rgb(0_0_0/0.3)]">
            <Pose art={phase.wrong ? "locked" : "remote"} className="size-[112px]" />
            <div className="grid justify-items-center gap-1 text-center">
              <p className="text-lg font-semibold">{mac ? "Sign in to your Mac" : "Sign in to your computer"}</p>
              {phase.wrong || phase.problem ? (
                <p role="alert" className="flex items-center gap-1.5 text-sm font-medium text-destructive">
                  <WarningCircleIcon weight="fill" size={16} />
                  {phase.problem ?? (phase.account !== undefined ? "Wrong password" : "Wrong name or password")}
                </p>
              ) : phase.account !== undefined ? (
                <p className="text-sm text-balance text-muted-foreground">The password of {phase.account || "your account"}, once for this phone. It is checked by the {mac ? "Mac" : "computer"} and not kept.</p>
              ) : (
                <p className="text-sm text-muted-foreground">{mac ? "Your Mac login. Forgotten on reload." : "Its own login. Forgotten on reload."}</p>
              )}
            </div>
            {phase.wants.includes("username") && (
              <label className="relative w-full">
                <UserIcon weight="bold" size={18} className="pointer-events-none absolute top-1/2 left-3.5 -translate-y-1/2 text-muted-foreground" />
                <Input name="username" aria-label="Account name" placeholder="Account name" defaultValue={remembered?.username} autoCapitalize="none" autoCorrect="off" autoComplete="username" required className="pl-10" />
              </label>
            )}
            <label className="relative w-full">
              <LockSimpleIcon weight="bold" size={18} className="pointer-events-none absolute top-1/2 left-3.5 -translate-y-1/2 text-muted-foreground" />
              <Input name="password" aria-label="Password" placeholder="Password" type={reveal ? "text" : "password"} autoComplete="current-password" required autoFocus={phase.wrong} className="px-10" />
              <button type="button" aria-label={reveal ? "Hide the password" : "Show the password"} aria-pressed={reveal} onClick={() => setReveal(!reveal)} className="absolute top-1/2 right-1.5 grid size-9 -translate-y-1/2 place-items-center rounded-full text-muted-foreground hover:text-foreground">
                {reveal ? <EyeSlashIcon weight="bold" size={18} /> : <EyeIcon weight="bold" size={18} />}
              </button>
            </label>
            {phase.account === undefined && (
              <div className="flex w-full items-center justify-between gap-3 px-1 text-sm font-medium">
                Remember on this phone
                <Switch label="Remember on this phone" checked={remember} onChange={setRemember} />
              </div>
            )}
            <Button type="submit" className="w-full" disabled={proving}>
              {proving ? "Checking" : "Sign in"}
            </Button>
          </form>
        )}
      </div>
      {phase.is === "showing" && touch && (
        <div className="grid shrink-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-2 land:col-start-3 land:row-span-2 land:row-start-1 land:min-h-0 land:grid-cols-1 land:grid-rows-[minmax(0,1fr)_auto] land:justify-items-center">
          <textarea
            ref={typist}
            aria-label="Type on the computer"
            defaultValue={"\u200b"}
            autoCapitalize="none"
            autoCorrect="off"
            autoComplete="off"
            spellCheck={false}
            onFocus={() => setTyping(true)}
            onBlur={() => setTyping(false)}
            onChange={(e) => !(e.nativeEvent as InputEvent).isComposing && typed(e.currentTarget)}
            onCompositionEnd={(e) => typed(e.currentTarget)}
            className="pointer-events-none absolute h-px w-px resize-none opacity-0 text-[16px]"
          />
          <div role="toolbar" aria-label="Keys" className="no-scrollbar flex min-w-0 touch-pan-x gap-1.5 overflow-x-auto land:grid land:min-h-0 land:self-stretch land:touch-pan-y land:grid-cols-1 land:content-start land:overflow-x-hidden land:overflow-y-auto">
            {MODS.map(({ id, word, sign }) => (
              <button key={id} type="button" aria-pressed={held.includes(id)} onClick={() => toggle(id)} className={cn(KEY, held.includes(id) ? "bg-mint text-mint-ink" : "bg-soft")}>
                <span className="font-sans text-base font-medium">{sign}</span>
                <span className="land:sr-only">{word}</span>
              </button>
            ))}
            {(
              [
                ["esc", "esc", SYM.esc],
                ["tab", "⇥", SYM.tab],
                ["↑", "↑", SYM.up],
                ["↓", "↓", SYM.down],
                ["←", "←", SYM.left],
                ["→", "→", SYM.right],
                ["del", "⌫", SYM.back],
                ["return", "↩", SYM.enter],
              ] as const
            ).map(([word, sign, sym]) => (
              <RowKey key={word} word={word} sign={sign} hold={word !== "esc" && word !== "tab" && word !== "return"} press={() => key(sym)} />
            ))}
          </div>
          <KeyboardMenu
            phone={typing}
            negi={soft}
            onPhone={() => {
              setSoft(false);
              if (document.activeElement === typist.current) typist.current?.blur();
              else typist.current?.focus({ preventScroll: true });
            }}
            onNegi={() => {
              typist.current?.blur();
              setSoft(!soft);
            }}
          />
        </div>
      )}
      {phase.is === "showing" && touch && soft && (
        <div className="shrink-0 land:col-start-2 land:row-start-2">
          <SoftKeys press={key} symOf={symOf} />
        </div>
      )}
    </main>
  );
}

/** How the picture comes, as an icon and a number: live video with its round trip, or VNC. */
// `compact`: the rail beside a phone on its side is one button wide; the icon says VNC there.
function Via({ via, trip, dark, compact, className }: { via: "video" | "vnc"; trip: number | null; dark?: boolean; compact?: boolean; className?: string }) {
  const live = via === "video";
  const ms = trip === null ? null : `${trip} ms`;
  return (
    <p className={cn("flex items-center gap-1 font-semibold tabular-nums", live ? "text-mint" : dark ? "text-white/85" : "text-muted-foreground", className)} title={live ? "Live video" : "Screen Sharing (VNC)"}>
      {live ? <BroadcastIcon weight="bold" size={14} /> : <DesktopIcon weight="bold" size={14} />}
      {live ? (ms ?? "Live") : ms ? (compact ? ms : `VNC · ${ms}`) : "VNC"}
    </p>
  );
}

/** One key of the row under the screen; with `hold` it repeats while held. */
function RowKey({ word, sign, hold, press }: { word: string; sign: string; hold: boolean; press: () => void }) {
  return (
    <button type="button" aria-label={word} {...(hold ? repeats(press) : { onClick: press })} className={cn(KEY, "bg-soft select-none active:bg-soft-strong [-webkit-touch-callout:none]")}>
      <span className="land:hidden">{word}</span>
      <span aria-hidden className="hidden font-sans text-base land:inline">{sign}</span>
    </button>
  );
}
