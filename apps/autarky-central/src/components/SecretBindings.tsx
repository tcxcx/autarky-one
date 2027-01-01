import type { SecretBindingHealthView } from "../generated";

interface SecretBindingsProps {
  bindings: readonly SecretBindingHealthView[];
}

export function SecretBindings({ bindings }: SecretBindingsProps) {
  const degraded = bindings.filter((binding) => !binding.healthy).length;
  return (
    <details className="disclosure" open={degraded > 0}>
      <summary>
        <span>Bound secrets</span>
        <span className="mono">{bindings.length}</span>
        <span className="state" data-tone={degraded > 0 ? "bad" : "ok"}>
          {degraded > 0 ? `${degraded} degraded` : "healthy"}
        </span>
      </summary>
      <div className="disclosure-body">
        <div>
          {bindings.map((binding) => (
            <div className="kv-row" key={binding.refUri}>
              <span className="mono">{binding.refUri}</span>
              <span className="meta-row">
                {binding.rateLimitRemaining !== null && (
                  <span className="mono">{binding.rateLimitRemaining} rem</span>
                )}
                <span className="state" data-tone={binding.healthy ? "ok" : "bad"}>
                  {binding.healthy ? "healthy" : "degraded"}
                </span>
              </span>
            </div>
          ))}
        </div>
      </div>
    </details>
  );
}
