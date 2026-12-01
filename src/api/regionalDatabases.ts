import { getMemorySessionToken } from "./memory-session.ts";
import { databaseGeneration, sameView, viewDatabaseId } from "../runtime/databaseContext.ts";

export type RegionItem = {
  database_id: string;
  code: string;
  name: string;
  database_name: string;
  state: string;
  config_revision: number;
  is_default: boolean;
  origin: string;
  failure_code?: string | null;
  failure_message?: string | null;
};

type ApiErrorBody = { code?: string; message?: string };

async function request(
  baseUrl: string,
  path: string,
  init: { method?: string; body?: unknown; idempotencyKey?: string },
  viewHeader = false,
): Promise<{ status: number; body: unknown; generation: number; databaseId: string | null }> {
  const generation = databaseGeneration();
  const databaseId = viewDatabaseId();
  const headers = new Headers();
  const token = getMemorySessionToken();
  if (token) headers.set("authorization", `Bearer ${token}`);
  if (init.body !== undefined) headers.set("content-type", "application/json");
  if (init.idempotencyKey) headers.set("Idempotency-Key", init.idempotencyKey);
  if (viewHeader && databaseId) headers.set("X-Database-Id", databaseId);
  const response = await fetch(`${baseUrl.replace(/\/$/, "")}${path}`, {
    method: init.method ?? "GET",
    headers,
    body: init.body === undefined ? undefined : JSON.stringify(init.body),
  });
  const text = await response.text();
  const body = text ? JSON.parse(text) as unknown : null;
  return { status: response.status, body, generation, databaseId };
}

export function isCurrent(result: { generation: number; databaseId: string | null }): boolean {
  return sameView(result.generation, result.databaseId);
}

export function messageOf(body: unknown, fallback: string): string {
  if (body && typeof body === "object" && "message" in body) {
    const message = (body as ApiErrorBody).message;
    if (message) return message;
  }
  return fallback;
}

export async function listRegions(baseUrl: string) {
  return request(baseUrl, "/api/v2/databases", {});
}

export function readRuntimeDatabase(baseUrl: string) { return request(baseUrl, "/api/v2/databases/runtime", {}); }
export function activateRuntimeDatabase(baseUrl: string, databaseId: string, generation: number) {
  return request(baseUrl, "/api/v2/databases/runtime", {method:"POST",body:{database_id:databaseId,expected_generation:generation}});
}

export async function createRegion(baseUrl: string, code: string, name: string, purpose: string, idempotencyKey: string) {
  return request(baseUrl, "/api/v2/databases", {
    method: "POST",
    idempotencyKey,
    body: { code, name, purpose },
  });
}

export async function readRegion(baseUrl: string, databaseId: string) {
  return request(baseUrl, `/api/v2/databases/${databaseId}`, {});
}

export async function initializeRegion(baseUrl: string, databaseId: string, expectedRevision: number) {
  return request(baseUrl, `/api/v2/databases/${databaseId}/initialize`, {
    method: "POST",
    body: { expected_revision: expectedRevision },
  });
}

export async function patchRegion(baseUrl: string, databaseId: string, expectedRevision: number, name: string) {
  return request(baseUrl, `/api/v2/databases/${databaseId}`, {
    method: "PATCH",
    body: { expected_revision: expectedRevision, name },
  });
}

export async function unregisterRegion(baseUrl: string, databaseId: string) {
  return request(baseUrl, `/api/v2/databases/${databaseId}`, { method: "DELETE" });
}

export async function dropPreview(baseUrl: string, databaseId: string) {
  return request(baseUrl, `/api/v2/databases/${databaseId}/drop-preview`, { method: "POST", body: {} });
}

export async function dropPhysical(
  baseUrl: string,
  databaseId: string,
  databaseName: string,
  configRevision: number,
) {
  return request(baseUrl, `/api/v2/databases/${databaseId}/drop`, {
    method: "POST",
    body: { database_id: databaseId, database_name: databaseName, config_revision: configRevision },
  });
}

export async function copyParameters(baseUrl: string, databaseId: string, sourceDatabaseId: string, tables: string[]) {
  return request(baseUrl, `/api/v2/databases/${databaseId}/copy-parameters`, {
    method: "POST",
    body: { source_database_id: sourceDatabaseId, tables },
  });
}

export function regionState(body: unknown): string {
  if (!body || typeof body !== "object") return "";
  const wrapped = body as { database?: { state?: string }; state?: string };
  return wrapped.database?.state ?? wrapped.state ?? "";
}

export function regionFailure(body: unknown): string {
  if (!body || typeof body !== "object") return "";
  const wrapped = body as { database?: { failure_message?: string | null }; failure_message?: string | null };
  return wrapped.database?.failure_message ?? wrapped.failure_message ?? "";
}

export async function waitRegion(baseUrl: string, databaseId: string, attempts = 40) {
  let last = await readRegion(baseUrl, databaseId);
  for (let index = 0; index < attempts; index += 1) {
    const state = regionState(last.body);
    if (state === "ready" || state === "failed" || state === "disabled") return last;
    await new Promise((resolve) => setTimeout(resolve, 500));
    last = await readRegion(baseUrl, databaseId);
  }
  return last;
}

export async function readParameter(baseUrl: string, key: string) {
  return request(baseUrl, `/api/v2/parameters/device_communications?record_key=${encodeURIComponent(key)}`, {}, true);
}

export async function saveParameter(
  baseUrl: string,
  key: string,
  record: Record<string, unknown>,
  expectedVersion: number,
) {
  return request(baseUrl, `/api/v2/parameters/device_communications/${encodeURIComponent(key)}`, {
    method: "PUT",
    body: { record, database_id: viewDatabaseId(), expected_version: expectedVersion },
  }, true);
}
