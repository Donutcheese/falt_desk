import { getMemorySessionToken } from "./memory-session.ts";
import { databaseGeneration, sameView, viewDatabaseId } from "../runtime/databaseContext.ts";

export type FieldPolicy = {
  enabled: boolean;
  destination: string;
  kinds: string[];
};

async function request(baseUrl: string, path: string, init: { method?: string; body?: unknown }, viewHeader: boolean) {
  const generation = databaseGeneration();
  const databaseId = viewDatabaseId();
  const headers = new Headers();
  const token = getMemorySessionToken();
  if (token) headers.set("authorization", `Bearer ${token}`);
  if (init.body !== undefined) headers.set("content-type", "application/json");
  if (viewHeader && databaseId) headers.set("X-Database-Id", databaseId);
  const response = await fetch(`${baseUrl.replace(/\/$/, "")}${path}`, {
    method: init.method ?? "GET",
    headers,
    body: init.body === undefined ? undefined : JSON.stringify(init.body),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) as unknown : null, generation, databaseId };
}

export function isCurrentField(result: { generation: number; databaseId: string | null }) {
  return sameView(result.generation, result.databaseId);
}

export function readFieldPolicy(baseUrl: string) {
  return request(baseUrl, "/api/v2/field/comtrade-policy", {}, true);
}

export function saveFieldPolicy(baseUrl: string, body: unknown) {
  return request(baseUrl, "/api/v2/field/comtrade-policy", { method: "PUT", body }, true);
}

export function readFieldLink(baseUrl: string) {
  return request(baseUrl, "/api/v2/field/link", {}, false);
}

export function inspectFieldLink(baseUrl: string, directory: string, ecsHost: string, ecsPort: number) {
  return request(baseUrl, "/api/v2/field/link/inspect", { method: "POST", body: { directory, ecs_host: ecsHost, ecs_port: ecsPort } }, false);
}

export function startFieldLink(baseUrl: string, directory: string, ecsHost: string, ecsPort: number) {
  return request(baseUrl, "/api/v2/field/link/start", { method: "POST", body: { directory, ecs_host: ecsHost, ecs_port: ecsPort } }, false);
}

export function stopFieldLink(baseUrl: string) {
  return request(baseUrl, "/api/v2/field/link/stop", { method: "POST", body: {} }, false);
}
