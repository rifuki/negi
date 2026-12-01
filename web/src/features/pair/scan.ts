// Reading a pairing QR with the camera, for the installed app: the system camera opens a
// scanned link in the browser, whose storage is not the Home Screen app's.

import wasm from "zxing-wasm/reader/zxing_reader.wasm?url";

export type Detector = { detect(source: HTMLVideoElement): Promise<{ rawValue: string }[]> };

type NativeDetector = { new (options: { formats: string[] }): Detector; getSupportedFormats(): Promise<string[]> };

/** The browser's own reader where it has one (Chrome on Android), otherwise zxing compiled to
 * WebAssembly. That one is loaded only now, and from this server: never a CDN. */
export async function detector(): Promise<Detector> {
  const native = (window as { BarcodeDetector?: NativeDetector }).BarcodeDetector;
  if (native && (await native.getSupportedFormats().catch((): string[] => [])).includes("qr_code")) {
    return new native({ formats: ["qr_code"] });
  }
  const { BarcodeDetector, prepareZXingModule } = await import("barcode-detector/ponyfill");
  // Fetched and compiled before the first frame, so a failure shows as one, not as no code found.
  await prepareZXingModule({
    overrides: { locateFile: (path: string, prefix: string) => (path.endsWith(".wasm") ? wasm : prefix + path) },
    fireImmediately: true,
  });
  return new BarcodeDetector({ formats: ["qr_code"] });
}

/** Whether this browser can be asked for a camera at all. */
export const canScan = () => typeof navigator !== "undefined" && Boolean(navigator.mediaDevices?.getUserMedia);

const CODE = /^([A-Z0-9]{4})-?([A-Z0-9]{4})$/i;

/** A pairing code as typed: eight letters and digits, in capitals, without the dash. */
export function plainCode(text: string): string | null {
  const m = CODE.exec(text.trim());
  return m ? (m[1] + m[2]).toUpperCase() : null;
}

/** What a scanned QR says: this negi's pairing link, a code on its own, a link to some other
 * negi (a QR from another computer's terminal), or nothing of ours. */
export function readScan(text: string, host: string): { code: string } | { elsewhere: string } | null {
  const bare = plainCode(text);
  if (bare) return { code: bare };
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return null;
  }
  const code = plainCode(decodeURIComponent(url.hash.slice(1)));
  if (url.pathname !== "/pair" || !code) return null;
  return url.host === host ? { code } : { elsewhere: url.host };
}
