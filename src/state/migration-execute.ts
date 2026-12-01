import { apiBase } from "../api.ts";
import {
  executeLegacyMigration as apiExecuteLegacyMigration,
  type ExecuteLegacyMigrationCall,
  type LegacyMigrationExecuteResult,
} from "../api/migration-api.ts";
import { ApiError } from "../api/errors.ts";
import { getMemorySessionToken } from "../api/memory-session.ts";
import type { MigrationExecuteRequest } from "../api/supplement-contract.ts";
import type { Clock } from "../runtime/deps.ts";

export type { LegacyMigrationExecuteResult, ExecuteLegacyMigrationCall };

export type ExecuteLegacyMigrationInput = {
  body: MigrationExecuteRequest;
  signal: AbortSignal;
  /**
   * §7 L554 / L573：用户每次确认执行时生成一次；手动重试沿用同一 key。
   * 见 `api/migration-api.ts` {@link ExecuteLegacyMigrationCall}。
   */
  idempotencyKey: string;
};

export type ExecuteLegacyMigrationDeps = {
  baseUrl?: string;
  getToken?: () => string | null;
  fetch?: typeof fetch;
  clock?: Clock;
  timeoutMs?: number;
};

/** S-MIG-STATE：默认 `apiBase()` + 内存会话 token。 */
export function executeLegacyMigration(
  input: ExecuteLegacyMigrationInput,
  deps?: ExecuteLegacyMigrationDeps,
): Promise<LegacyMigrationExecuteResult> {
  const call: ExecuteLegacyMigrationCall = {
    signal: input.signal,
    idempotencyKey: input.idempotencyKey,
  };
  return apiExecuteLegacyMigration(
    {
      baseUrl: deps?.baseUrl ?? apiBase(),
      getToken: deps?.getToken ?? getMemorySessionToken,
      fetch: deps?.fetch,
      clock: deps?.clock,
      timeoutMs: deps?.timeoutMs,
    },
    input.body,
    call,
  );
}

/** 422 `migration_invalid` 时取 `details.rule`；否则 undefined。 */
export function migrationInvalidRuleOf(e: unknown): string | undefined {
  if (!(e instanceof ApiError)) return undefined;
  if (e.kind !== "http" || e.status !== 422 || e.code !== "migration_invalid") return undefined;
  const rule = e.details?.rule;
  return typeof rule === "string" && rule.trim() !== "" ? rule : undefined;
}
