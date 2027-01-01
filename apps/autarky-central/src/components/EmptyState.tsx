import type { ReactNode } from "react";

interface EmptyStateProps {
  title: string;
  children: ReactNode;
  actions?: ReactNode;
  framed?: boolean;
}

export function EmptyState({
  title,
  children,
  actions,
  framed = false,
}: EmptyStateProps) {
  return (
    <div className="empty-state" data-framed={framed}>
      <h3>{title}</h3>
      <p>{children}</p>
      {actions && <div className="button-row">{actions}</div>}
    </div>
  );
}
