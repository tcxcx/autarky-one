import type { DeviceClass } from "../generated";

interface DeviceIllustrationProps {
  deviceClass: DeviceClass;
  online?: boolean;
  compact?: boolean;
}

export function DeviceIllustration({
  deviceClass,
  online = true,
  compact = false,
}: DeviceIllustrationProps) {
  const width = compact ? 34 : 68;
  const height = compact ? 26 : 48;
  const ledColor = online ? "var(--status-ok)" : "var(--text-muted)";

  switch (deviceClass) {
    case "mac_studio_or_book":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="12" y="7" width="44" height="27" rx="3.2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="15" y="10" width="38" height="21" rx="1.6" fill="var(--hw-screen)" />
          <rect x="19" y="14" width="16" height="2.4" rx="1.2" fill="var(--accent)" opacity="0.9" />
          <rect x="19" y="19" width="24" height="2" rx="1" fill="var(--hw-line)" opacity="0.65" />
          <rect x="19" y="23.5" width="12" height="2" rx="1" fill="var(--hw-line)" opacity="0.45" />
          <path d="M5 35.5h58l-3.5 5a2 2 0 0 1-1.6.9H10.1a2 2 0 0 1-1.6-.9L5 35.5z" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="29" y="36.2" width="10" height="1.6" rx="0.8" fill="var(--hw-line)" />
          <circle cx="51" cy="12.5" r="1.4" fill={ledColor} />
        </svg>
      );
    case "linux_omarchy":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="9" y="6" width="33" height="26" rx="2.5" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="12" y="9" width="27" height="20" rx="1.2" fill="var(--hw-screen)" />
          <rect x="14.5" y="11.5" width="11" height="15" rx="1" stroke="var(--accent)" strokeWidth="1.2" opacity="0.9" />
          <rect x="27.5" y="11.5" width="9" height="6.8" rx="1" stroke="var(--hw-line)" strokeWidth="1.1" />
          <rect x="27.5" y="20" width="9" height="6.5" rx="1" stroke="var(--hw-line)" strokeWidth="1.1" />
          <path d="M22 32h7v5h-7zM16 37h19" stroke="var(--hw-line)" strokeWidth="1.4" strokeLinecap="round" />
          <rect x="46" y="7" width="14" height="32" rx="2.2" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <path d="M49.5 14h7M49.5 18h7M49.5 22h7" stroke="var(--hw-line)" strokeWidth="1.2" strokeLinecap="round" />
          <circle cx="53" cy="32.5" r="2" fill={ledColor} />
        </svg>
      );
    case "windows_pc":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="8" y="8" width="35" height="25" rx="2.2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="11" y="11" width="29" height="19" rx="1.1" fill="var(--hw-screen)" />
          <rect x="19" y="15.5" width="5.5" height="4.5" rx="0.6" fill="var(--accent)" opacity="0.85" />
          <rect x="26" y="15.5" width="5.5" height="4.5" rx="0.6" fill="var(--accent)" opacity="0.6" />
          <rect x="19" y="21.5" width="5.5" height="4.5" rx="0.6" fill="var(--accent)" opacity="0.6" />
          <rect x="26" y="21.5" width="5.5" height="4.5" rx="0.6" fill="var(--accent)" opacity="0.85" />
          <path d="M22.5 33h6v4.5h-6zM16 38.5h19" stroke="var(--hw-line)" strokeWidth="1.4" strokeLinecap="round" />
          <rect x="46.5" y="6" width="14" height="34" rx="2" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="49.5" y="10" width="8" height="15" rx="1" fill="var(--hw-screen)" stroke="var(--hw-line)" strokeWidth="1" />
          <circle cx="53.5" cy="17.5" r="2.8" stroke="var(--accent)" strokeWidth="1.2" opacity="0.8" />
          <circle cx="53.5" cy="33" r="1.8" fill={ledColor} />
        </svg>
      );
    case "raspberry_pi":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="10" y="9" width="48" height="30" rx="3" fill="var(--hw-pcb)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="14" y="12.5" width="32" height="5" rx="1" fill="var(--hw-screen)" stroke="var(--hw-line)" strokeWidth="1" />
          <path d="M16.5 14.2v1.6M20 14.2v1.6M23.5 14.2v1.6M27 14.2v1.6M30.5 14.2v1.6M34 14.2v1.6M37.5 14.2v1.6M41 14.2v1.6" stroke="var(--status-warn)" strokeWidth="1.2" strokeLinecap="round" />
          <rect x="20" y="21.5" width="12" height="12" rx="1.6" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="1.2" />
          <rect x="48" y="14" width="12" height="9" rx="1.2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.2" />
          <rect x="48" y="26" width="12" height="8" rx="1.2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.2" />
          <circle cx="15" cy="34.5" r="2" fill={ledColor} />
          <circle cx="38" cy="28" r="2.2" fill="var(--accent)" opacity="0.7" />
        </svg>
      );
    case "microcontroller":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="12" y="11" width="44" height="26" rx="2.5" fill="var(--hw-pcb)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="6" y="19" width="8" height="10" rx="1.2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.2" />
          <rect x="25" y="19" width="18" height="10" rx="1.4" fill="var(--hw-screen)" stroke="var(--hw-line)" strokeWidth="1.1" />
          <path d="M27.5 16v3M31.5 16v3M35.5 16v3M39.5 16v3M27.5 29v3M31.5 29v3M35.5 29v3M39.5 29v3" stroke="var(--hw-line)" strokeWidth="1.2" strokeLinecap="round" />
          <path d="M18 13.5h32M18 34.5h32" stroke="var(--status-warn)" strokeWidth="1.8" strokeDasharray="2 3" strokeLinecap="round" />
          <circle cx="49" cy="18.5" r="1.9" fill={ledColor} />
          <circle cx="49" cy="24.5" r="1.6" fill="var(--accent)" />
        </svg>
      );
    case "server":
      return (
        <svg width={width} height={height} viewBox="0 0 68 48" fill="none" aria-hidden="true">
          <rect x="9" y="8" width="50" height="9" rx="2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="9" y="19.5" width="50" height="9" rx="2" fill="var(--hw-shell)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <rect x="9" y="31" width="50" height="9" rx="2" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="1.4" />
          <path d="M15 12.5h18M15 24h18M15 35.5h18" stroke="var(--hw-line)" strokeWidth="1.4" strokeLinecap="round" />
          <circle cx="49" cy="12.5" r="1.8" fill={ledColor} />
          <circle cx="53.5" cy="12.5" r="1.8" fill="var(--accent)" />
          <circle cx="49" cy="24" r="1.8" fill={ledColor} />
          <circle cx="53.5" cy="24" r="1.8" fill="var(--hw-line)" />
          <circle cx="49" cy="35.5" r="1.8" fill={online ? "var(--status-warn)" : "var(--text-muted)"} />
          <circle cx="53.5" cy="35.5" r="1.8" fill="var(--hw-line)" />
        </svg>
      );
  }
}
