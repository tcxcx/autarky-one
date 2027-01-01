declare module "bun:test" {
  interface Matchers<T> {
    toBe(expected: unknown): void;
    toEqual(expected: unknown): void;
    toMatch(expected: RegExp | string): void;
    toHaveLength(expected: number): void;
    toContain(expected: string): void;
    toBeNull(): void;
    toBeGreaterThan(expected: number): void;
    toBeLessThanOrEqual(expected: number): void;
    readonly not: Matchers<T>;
  }

  export function describe(name: string, fn: () => void | Promise<void>): void;
  export function test(name: string, fn: () => void | Promise<void>): void;
  export function expect<T>(actual: T): Matchers<T>;
}

declare const Bun: {
  file(path: string | URL): {
    text(): Promise<string>;
  };
  Glob: new (pattern: string) => {
    scan(root: string): AsyncIterable<string>;
  };
};
