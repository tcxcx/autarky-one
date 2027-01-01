interface IconProps {
  size?: number;
}

export function IconSliders({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M4 7h10M18 7h2M4 12h4M12 12h8M4 17h12M20 17h0" stroke="currentColor" strokeWidth="1.2" />
      <circle cx="16" cy="7" r="2" stroke="currentColor" strokeWidth="1.2" />
      <circle cx="10" cy="12" r="2" stroke="currentColor" strokeWidth="1.2" />
      <circle cx="18" cy="17" r="2" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconGrid({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="3.5" y="3.5" width="7" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="13.5" y="3.5" width="7" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="3.5" y="13.5" width="7" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="13.5" y="13.5" width="7" height="7" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconList({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M4 7h16M4 12h16M4 17h16" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconPlus({ size = 16 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M12 5v14M5 12h14" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconMore({ size = 16 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <circle cx="5.5" cy="12" r="1.5" fill="currentColor" />
      <circle cx="12" cy="12" r="1.5" fill="currentColor" />
      <circle cx="18.5" cy="12" r="1.5" fill="currentColor" />
    </svg>
  );
}

export function IconLibrary({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="3" y="4" width="8" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="13" y="4" width="8" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="3" y="13" width="8" height="7" stroke="currentColor" strokeWidth="1.2" />
      <rect x="13" y="13" width="8" height="7" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconRadar({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <circle cx="12" cy="12" r="8.5" stroke="currentColor" strokeWidth="1.2" />
      <circle cx="12" cy="12" r="4.5" stroke="currentColor" strokeWidth="1.2" />
      <circle cx="12" cy="12" r="1.6" fill="currentColor" />
      <path d="M12 12l5.5-5.5" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconTerminal({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="3" y="4.5" width="18" height="15" stroke="currentColor" strokeWidth="1.2" />
      <path d="M7.5 10l3 2.5-3 2.5M12.5 15h4" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconSearch({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <circle cx="11" cy="11" r="6.5" stroke="currentColor" strokeWidth="1.2" />
      <path d="M16 16l4.5 4.5" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconClose({ size = 20 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M6 6l12 12M18 6L6 18" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconShield({ size = 14 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M12 3l7.5 3v5.5c0 4.6-3.2 8.4-7.5 9.5-4.3-1.1-7.5-4.9-7.5-9.5V6L12 3z" stroke="currentColor" strokeWidth="1.2" />
      <path d="M8.8 12l2.2 2.2 4.4-4.4" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconMic({ size = 18 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="9" y="3.5" width="6" height="11" rx="3" stroke="currentColor" strokeWidth="1.2" />
      <path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconCopy({ size = 13 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="9" y="9" width="11" height="11" stroke="currentColor" strokeWidth="1.2" />
      <path d="M5 15V6a2 2 0 0 1 2-2h9" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconChevronRight({ size = 16 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <path d="M9 6l6 6-6 6" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

export function IconWarning({ size = 44 }: IconProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 44 44" aria-hidden="true">
      <path d="M22 3 43 41H1z" fill="currentColor" />
      <path d="M20.5 16h3v13h-3zM20.5 32.5h3v3h-3z" fill="var(--color-ink-black)" />
    </svg>
  );
}
