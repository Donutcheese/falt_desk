import { useCallback, useMemo, useRef } from "react";

/** 非 React：请求代际 + 中止上一 in-flight 请求。 */
export class RequestScope {
  private generation = 0;
  private controller: AbortController | null = null;

  bump(): number {
    this.generation += 1;
    return this.generation;
  }

  isCurrent(value: number): boolean {
    return value === this.generation;
  }

  nextSignal(): AbortSignal {
    this.controller?.abort();
    this.controller = new AbortController();
    return this.controller.signal;
  }

  abort(): void {
    this.controller?.abort();
    this.controller = null;
  }
}

/** 与 front-code `useGeneration` 同形，额外提供 nextSignal（WavePage abortRef 可合并为此）。 */
/** front-code 迁移后删除 `useGeneration.ts`，改用此 hook（同形 + nextSignal）。 */
export function useRequestScope() {
  const scope = useRef(new RequestScope());
  const bump = useCallback(() => scope.current.bump(), []);
  const isCurrent = useCallback((value: number) => scope.current.isCurrent(value), []);
  const nextSignal = useCallback(() => scope.current.nextSignal(), []);
  const abort = useCallback(() => scope.current.abort(), []);
  const current=useCallback(() => scope.current["generation"], []);
  return useMemo(() => ({ bump, isCurrent, nextSignal, abort, current }), [bump,isCurrent,nextSignal,abort,current]);
}

export const useGeneration = useRequestScope;
