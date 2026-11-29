// The guide to what the screen needs from macOS. Each step reads its state from the Mac every
// two seconds while the sheet is open, so it turns done the moment the switch is on.

import { ArrowSquareOutIcon, CheckIcon, CircleNotchIcon, FolderOpenIcon, MonitorIcon } from "@phosphor-icons/react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Mark } from "@/components/Mark";
import { Pose } from "@/components/State";
import { Tile } from "@/components/Tile";
import { Button } from "@/components/ui/button";
import { Frame } from "@/features/sheets/parts";
import { useApp } from "@/lib/store";
import { cn } from "@/lib/utils";

type Pane = "record" | "control" | "sharing";

interface Access {
  supported: boolean;
  record?: boolean;
  control?: boolean;
  sharing?: boolean;
}

const authorised = () => ({ Authorization: `Bearer ${useApp.getState().token}` });

async function readAccess(): Promise<Access> {
  const response = await fetch("/api/screen/access", { headers: authorised() });
  if (!response.ok) throw new Error(`The Mac answered ${response.status}`);
  return response.json();
}

async function openOnMac(pane: Pane | "reveal") {
  const response = await fetch("/api/screen/settings", {
    method: "POST",
    headers: { ...authorised(), "Content-Type": "application/json" },
    body: JSON.stringify({ pane }),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error ?? "The Mac did not open it");
}

/** What each permission is in System Settings, and what it gives the screen. */
const STEPS: { pane: Pane; title: string; why: string; place: string; list: string; add: boolean }[] = [
  {
    pane: "record",
    title: "Screen Recording",
    why: "So negi can show your screen as live video.",
    place: "Privacy & Security",
    list: "Screen & System Audio Recording",
    add: true,
  },
  {
    pane: "control",
    title: "Accessibility",
    why: "So your taps, clicks and keys reach the Mac.",
    place: "Privacy & Security",
    list: "Accessibility",
    add: true,
  },
  {
    pane: "sharing",
    title: "Screen Sharing",
    why: "Optional. Used only when live video cannot start, and asks for your Mac login.",
    place: "General, Sharing",
    list: "Screen Sharing",
    add: false,
  },
];

export function AccessSheet() {
  const { data, error } = useQuery({ queryKey: ["screen-access"], queryFn: readAccess, refetchInterval: 2000 });
  const ready = data?.record && data?.control;
  return (
    <Frame title="Set up the screen" lead={<Tile icon={MonitorIcon} tone="accent" seed="screen" size="sm" />}>
      <div className="flex items-center gap-4 rounded-md bg-hero px-4 py-3 text-hero-ink">
        <Pose art="toggle" className="size-[76px] shrink-0" />
        <p className="text-sm font-medium text-balance">
          {data?.supported === false
            ? "Live video and control are only on a Mac."
            : ready
              ? "All set. negi can show your screen and take your taps."
              : "Two switches on your Mac. Each step here turns done by itself as soon as it is on."}
        </p>
      </div>
      {error && <p className="px-1 text-sm text-destructive">{error.message}</p>}
      {data?.supported !== false && (
        <ol className="grid gap-2">
          {STEPS.map((step, i) => (
            <Step key={step.pane} n={i + 1} step={step} done={data ? Boolean(data[step.pane]) : undefined} />
          ))}
        </ol>
      )}
      {data?.supported !== false && (
        <p className="rounded-md bg-card px-3 py-2.5 text-xs leading-relaxed text-muted-foreground">
          <span className="font-semibold text-foreground">On already, but still not done?</span> That switch belongs to an older negi. Select negi in the list, remove it
          with <kbd className="font-mono font-bold">−</kbd>, then add it again with <kbd className="font-mono font-bold">+</kbd>.
        </p>
      )}
    </Frame>
  );
}

function Step({ n, step, done }: { n: number; step: (typeof STEPS)[number]; done: boolean | undefined }) {
  // A finished step folds to one line; tapping it opens it again.
  const [open, setOpen] = useState(false);
  const shown = done === false || open;
  const opener = useMutation({ mutationFn: openOnMac });
  const optional = step.pane === "sharing";
  return (
    <li className="grid gap-3 rounded-md bg-card p-3">
      <button type="button" onClick={() => setOpen(!open)} aria-expanded={shown} className="flex items-center gap-3 text-left">
        <span
          className={cn(
            "grid size-8 shrink-0 place-items-center rounded-full text-sm font-bold tabular-nums transition-colors",
            done ? "bg-mint text-mint-ink" : "bg-soft text-foreground",
          )}
        >
          {done ? <CheckIcon weight="bold" size={16} /> : n}
        </span>
        <span className="min-w-0 flex-1">
          <span className="block font-semibold">{step.title}</span>
          <span className="block text-xs font-medium text-muted-foreground">{shown ? step.why : done ? "On" : ""}</span>
        </span>
        <span className={cn("shrink-0 text-xs font-semibold", done ? "text-mint" : "text-muted-foreground")}>
          {done === undefined ? <CircleNotchIcon size={14} className="animate-spin" /> : done ? "Done" : optional ? "Off" : "Not yet"}
        </span>
      </button>
      {shown && (
        <>
          <Settings place={step.place} list={step.list} />
          <ol className="grid gap-1.5 pl-1 text-sm">
            <Line k={1}>Tap Open on Mac below. System Settings opens on this page.</Line>
            {step.add ? (
              <>
                <Line k={2}>Turn on the switch next to negi.</Line>
                <Line k={3}>
                  Not in the list? Press <kbd className="font-mono font-bold">+</kbd>, or drag negi in from the Finder window that Show negi opens.
                </Line>
              </>
            ) : (
              <Line k={2}>Turn on Screen Sharing.</Line>
            )}
          </ol>
          <div className="flex flex-wrap gap-2">
            <Button size="md" variant={done ? "soft" : "default"} disabled={opener.isPending} onClick={() => opener.mutate(step.pane)} className="flex-1">
              <ArrowSquareOutIcon weight="bold" size={16} />
              Open on Mac
            </Button>
            {step.add && (
              <Button size="md" variant="soft" disabled={opener.isPending} onClick={() => opener.mutate("reveal")} className="flex-1">
                <FolderOpenIcon weight="bold" size={16} />
                Show negi
              </Button>
            )}
          </div>
          {opener.isError && <p className="text-xs text-destructive">{opener.error.message}</p>}
          {opener.isSuccess && !done && <p className="text-xs text-muted-foreground">Opened on your Mac. This turns done by itself once the switch is on.</p>}
        </>
      )}
    </li>
  );
}

function Line({ k, children }: { k: number; children: React.ReactNode }) {
  return (
    <li className="flex gap-2">
      <span className="w-3 shrink-0 text-right text-xs leading-5 font-bold text-muted-foreground tabular-nums">{k}</span>
      <span className="min-w-0 leading-5">{children}</span>
    </li>
  );
}

/** A small drawing of the row to look for in System Settings: where it is, and negi switched on. */
function Settings({ place, list }: { place: string; list: string }) {
  return (
    <div aria-hidden className="overflow-hidden rounded-sm border border-border bg-background">
      <div className="truncate border-b border-border px-3 py-1.5 text-[11px] font-medium text-muted-foreground">
        System Settings › {place} › <span className="font-semibold text-foreground">{list}</span>
      </div>
      <div className="flex items-center gap-2.5 px-3 py-2">
        {list === "Screen Sharing" ? <MonitorIcon weight="fill" size={22} className="text-muted-foreground" /> : <Mark size={22} />}
        <span className="flex-1 text-sm font-semibold">{list === "Screen Sharing" ? "Screen Sharing" : "negi"}</span>
        <span className="relative h-[18px] w-8 rounded-full bg-mint">
          <span className="absolute top-0.5 right-0.5 size-[14px] rounded-full bg-white shadow-sm" />
        </span>
      </div>
    </div>
  );
}
