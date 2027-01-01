import type { ReactNode } from "react";
import type { DeviceClass } from "../generated";

interface DeviceIllustrationProps {
  deviceClass: DeviceClass;
  online?: boolean;
  compact?: boolean;
}

const SHELL = "var(--hw-shell)";
const SHELL_ALT = "var(--hw-shell-alt)";
const SCREEN = "var(--hw-screen)";
const GLYPH = "var(--hw-glyph)";
const STEEL = "var(--hw-steel)";

function renderHardware(
  deviceClass: DeviceClass,
  led: string,
  key: string,
): ReactNode {
  switch (deviceClass) {
    case "mac_studio_or_book":
      return (
        <>
          <rect x="24" y="8" width="72" height="50" fill={SHELL} />
          <rect x="27" y="11" width="66" height="44" fill={SCREEN} stroke="none" />
          <path d="M33 19h18" stroke={key} strokeWidth="3" />
          <path d="M33 27h34M33 33h26M33 39h30" stroke={GLYPH} strokeWidth="1.5" />
          <circle cx="87" cy="17" r="2" fill={led} stroke="none" />
          <path d="M12 60h96v8H12z" fill={SHELL_ALT} />
          <path d="M50 60h20v2.5H50z" fill={STEEL} stroke="none" />
        </>
      );
    case "linux_omarchy":
      return (
        <>
          <rect x="10" y="10" width="68" height="46" fill={SHELL} />
          <rect x="13" y="13" width="62" height="40" fill={SCREEN} stroke="none" />
          <path d="M17 17h26v32H17z" stroke={key} strokeWidth="1.5" />
          <path d="M47 17h24v14H47zM47 35h24v14H47z" stroke={GLYPH} strokeWidth="1.5" />
          <path d="M40 56h8v11h-8zM28 67h32v4H28z" fill={SHELL_ALT} />
          <rect x="86" y="10" width="24" height="61" fill={SHELL} />
          <path d="M91 18h14M91 23h14M91 28h14M91 33h14" stroke={STEEL} strokeWidth="1.5" />
          <rect x="91" y="44" width="14" height="7" fill={key} stroke="none" />
          <circle cx="98" cy="62" r="2.5" fill={led} stroke="none" />
        </>
      );
    case "windows_pc":
      return (
        <>
          <rect x="10" y="10" width="68" height="46" fill={SHELL} />
          <rect x="13" y="13" width="62" height="40" fill={SCREEN} stroke="none" />
          <path d="M33 22h10v10H33zM45 22h10v10H45zM33 34h10v10H33z" fill={GLYPH} stroke="none" />
          <path d="M45 34h10v10H45z" fill={key} stroke="none" />
          <path d="M40 56h8v11h-8zM28 67h32v4H28z" fill={SHELL_ALT} />
          <rect x="86" y="10" width="24" height="61" fill={SHELL} />
          <circle cx="98" cy="26" r="8" fill={SHELL_ALT} />
          <path d="M98 26V19" stroke={key} strokeWidth="2" />
          <path d="M91 42h14M91 47h14" stroke={STEEL} strokeWidth="1.5" />
          <circle cx="98" cy="62" r="2.5" fill={led} stroke="none" />
        </>
      );
    case "raspberry_pi":
      return (
        <>
          <rect x="16" y="14" width="82" height="56" fill={SHELL} />
          <rect x="24" y="19" width="52" height="9" fill={SCREEN} stroke="none" />
          <path d="M27 22h46M27 25.5h46" stroke={STEEL} strokeWidth="1.5" strokeDasharray="1.5 2.5" />
          <rect x="36" y="36" width="22" height="22" fill={SCREEN} stroke="none" />
          <path d="M41 42h8" stroke={GLYPH} strokeWidth="1.5" />
          <circle cx="71" cy="47" r="5" fill={key} />
          <path d="M86 20h20v14H86zM86 38h20v10H86zM86 52h20v12H86z" fill={SHELL_ALT} />
          <circle cx="24" cy="62" r="2.5" fill={led} stroke="none" />
        </>
      );
    case "microcontroller":
      return (
        <>
          <rect x="18" y="18" width="88" height="48" fill={SHELL} />
          <rect x="10" y="33" width="18" height="18" fill={SHELL_ALT} />
          <path d="M34 23h64M34 61h64" stroke={SCREEN} strokeWidth="4" />
          <path d="M36 23h60M36 61h60" stroke={STEEL} strokeWidth="1.5" strokeDasharray="1.5 3.5" />
          <rect x="44" y="34" width="30" height="16" fill={SCREEN} stroke="none" />
          <path d="M49 42h10" stroke={GLYPH} strokeWidth="1.5" />
          <circle cx="86" cy="42" r="5" fill={key} />
          <circle cx="98" cy="42" r="2.5" fill={led} stroke="none" />
        </>
      );
    case "server":
      return (
        <>
          <path d="M14 12h92v17H14zM14 33h92v17H14zM14 54h92v17H14z" fill={SHELL} />
          <path d="M21 20.5h42M21 41.5h42M21 62.5h42" stroke={SCREEN} strokeWidth="6" strokeDasharray="2 3" />
          <rect x="76" y="17" width="10" height="7" fill={key} stroke="none" />
          <path d="M76 38h10v7H76zM76 59h10v7H76z" fill={SHELL_ALT} stroke="none" />
          <path d="M97 20.5h.01M97 41.5h.01M97 62.5h.01" stroke={led} strokeWidth="5" strokeLinecap="round" />
        </>
      );
  }
}

export function DeviceIllustration({
  deviceClass,
  online = true,
  compact = false,
}: DeviceIllustrationProps) {
  return (
    <svg
      width={compact ? 54 : 120}
      height={compact ? 36 : 80}
      viewBox="0 0 120 80"
      fill="none"
      stroke="var(--hw-line)"
      strokeWidth="0.8"
      aria-hidden="true"
    >
      {renderHardware(
        deviceClass,
        online ? "var(--status-ok)" : GLYPH,
        online ? "var(--te-accent)" : GLYPH,
      )}
    </svg>
  );
}
