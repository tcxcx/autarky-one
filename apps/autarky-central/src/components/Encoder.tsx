interface EncoderProps {
  positions: number;
  index: number;
}

const SWEEP_DEGREES = 240;

function angleFor(index: number, positions: number): number {
  if (positions < 2) {
    return 0;
  }
  return -SWEEP_DEGREES / 2 + (SWEEP_DEGREES / (positions - 1)) * index;
}

export function Encoder({ positions, index }: EncoderProps) {
  return (
    <svg
      className="encoder"
      width="96"
      height="96"
      viewBox="0 0 96 96"
      fill="none"
      aria-hidden="true"
    >
      {Array.from({ length: positions }, (_, position) => (
        <path
          key={position}
          d="M48 4v7"
          stroke={position === index ? "var(--te-accent)" : "var(--text-muted)"}
          strokeWidth="2"
          transform={`rotate(${angleFor(position, positions)} 48 48)`}
        />
      ))}
      <circle cx="48" cy="48" r="32" fill="var(--hw-shell-alt)" stroke="var(--hw-line)" strokeWidth="0.8" />
      <circle cx="48" cy="48" r="26" fill="var(--hw-shell)" />
      <path
        className="encoder-pointer"
        d="M48 24v13"
        stroke="var(--te-accent)"
        strokeWidth="4"
        style={{ transform: `rotate(${angleFor(index, positions)}deg)` }}
      />
    </svg>
  );
}
