import { CircleNotchIcon, KeyboardIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Pose } from "@/components/State";
import { Button } from "@/components/ui/button";
import { detector, readScan } from "@/features/pair/scan";
import { cn } from "@/lib/utils";

type Phase =
  | { is: "starting" }
  | { is: "looking"; elsewhere?: string }
  | { is: "denied" }
  | { is: "failed"; why: string };

/** The camera over the whole page, looking for a pairing QR. A code for this negi goes to
 * `found` at once; one for another computer says so and keeps looking. */
export function ScanSheet({ found, close }: { found: (code: string) => void; close: () => void }) {
  const video = useRef<HTMLVideoElement>(null);
  const [phase, setPhase] = useState<Phase>({ is: "starting" });
  const [hit, setHit] = useState(false);
  const done = useRef(found);
  useEffect(() => {
    done.current = found;
  }, [found]);

  useEffect(() => {
    let live = true;
    let stream: MediaStream | null = null;
    let timer = 0;
    (async () => {
      try {
        // Asked only now, after the tap: iOS keeps no camera grant for a Home Screen app.
        stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" }, audio: false });
      } catch (e) {
        const name = (e as DOMException).name;
        if (live) setPhase(name === "NotAllowedError" || name === "SecurityError" ? { is: "denied" } : { is: "failed", why: "The camera did not start." });
        return;
      }
      if (!live || !video.current) return stream.getTracks().forEach((t) => t.stop());
      video.current.srcObject = stream;
      await video.current.play().catch(() => {});
      let reader;
      try {
        reader = await detector();
      } catch {
        if (live) setPhase({ is: "failed", why: "The QR reader did not load." });
        return;
      }
      if (!live) return;
      setPhase({ is: "looking" });
      // A few frames a second is plenty for a code held still, and spares the battery.
      const look = async () => {
        if (!live || !video.current) return;
        if (video.current.readyState >= 2) {
          const codes = await reader.detect(video.current).catch(() => []);
          for (const { rawValue } of codes) {
            const read = readScan(rawValue, location.host);
            if (read && "code" in read) {
              live = false;
              setHit(true);
              setTimeout(() => done.current(read.code), 280);
              return;
            }
            if (read) setPhase({ is: "looking", elsewhere: read.elsewhere });
          }
        }
        timer = window.setTimeout(look, 200);
      };
      void look();
    })();
    return () => {
      live = false;
      clearTimeout(timer);
      stream?.getTracks().forEach((t) => t.stop());
    };
  }, []);

  useEffect(() => {
    const key = (e: KeyboardEvent) => e.key === "Escape" && close();
    addEventListener("keydown", key);
    return () => removeEventListener("keydown", key);
  }, [close]);

  const blocked = phase.is === "denied" || phase.is === "failed";
  return createPortal(
    <div role="dialog" aria-modal aria-label="Scan the QR" className="dark fixed inset-0 z-50 flex flex-col bg-black text-white">
      <div className="flex items-center justify-between px-4 pt-[max(16px,var(--safe-top))] pb-3">
        <p className="text-lg font-semibold">Scan the QR</p>
        <Button variant="soft" size="icon" aria-label="Close" onClick={close}>
          <XIcon weight="bold" size={18} />
        </Button>
      </div>

      <div className="relative mx-4 flex-1 overflow-hidden rounded-xl bg-neutral-900">
        <video ref={video} muted playsInline className={cn("absolute inset-0 size-full object-cover", blocked && "hidden")} />
        {!blocked && (
          <div aria-hidden className="absolute inset-0 grid place-items-center">
            {/* The window to aim with; the corners turn mint when a code is read. */}
            <div className={cn("relative aspect-square w-[68%] max-w-[300px] rounded-xl shadow-[0_0_0_9999px_rgb(0_0_0/0.45)] transition-colors", hit ? "text-mint" : "text-white")}>
              {["top-0 left-0 border-t-4 border-l-4 rounded-tl-xl", "top-0 right-0 border-t-4 border-r-4 rounded-tr-xl", "bottom-0 left-0 border-b-4 border-l-4 rounded-bl-xl", "bottom-0 right-0 border-b-4 border-r-4 rounded-br-xl"].map((c) => (
                <span key={c} className={cn("absolute size-10 border-current", c)} />
              ))}
            </div>
          </div>
        )}
        {phase.is === "starting" && (
          <div className="absolute inset-0 grid place-items-center">
            <CircleNotchIcon weight="bold" size={28} className="animate-spin opacity-80" />
          </div>
        )}
        {blocked && (
          <div className="absolute inset-0 grid place-items-center p-6 text-center">
            <div className="grid justify-items-center gap-3">
              <Pose art={phase.is === "denied" ? "locked" : "lost"} className="size-36" />
              <p className="text-lg font-semibold">{phase.is === "denied" ? "The camera is off for negi" : "Couldn't start the camera"}</p>
              <p className="max-w-[300px] text-sm text-white/70">
                {phase.is === "denied" ? "Allow the camera for this site in the browser's settings, or type the code instead." : phase.why}
              </p>
            </div>
          </div>
        )}
      </div>

      <div className="grid gap-3 px-4 pt-4 pb-[max(16px,env(safe-area-inset-bottom))]">
        <p className={cn("min-h-5 text-center text-sm", phase.is === "looking" && phase.elsewhere ? "font-medium text-amber-300" : "text-white/70")}>
          {phase.is === "looking" && phase.elsewhere
            ? `That QR is for ${phase.elsewhere}, not this negi.`
            : phase.is === "looking" || phase.is === "starting"
              ? "Point it at the QR that negi pair shows."
              : ""}
        </p>
        <Button variant="soft" className="w-full" onClick={close}>
          <KeyboardIcon weight="bold" size={18} />
          Type the code instead
        </Button>
      </div>
    </div>,
    document.body,
  );
}
