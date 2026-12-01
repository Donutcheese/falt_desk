/**
 * 类型门禁：旧调用应 @ts-expect-error；新调用应通过 tsc。
 * 本轮不执行测试；交 QA 在 npm ci 后跑 typecheck。
 */
import type { CallArgs } from "./client.ts";
import { createClient } from "./client.ts";
import { createCallV1 } from "./client-v1.ts";

const client = createClient({ baseUrl: "http://127.0.0.1:18443", getToken: () => null });
const callV1 = createCallV1({ baseUrl: "http://127.0.0.1:18443" });
const signal = new AbortController().signal;

// @ts-expect-error 缺必填 query
void client.call("GET /api/v2/waves/{id}/window", { path: { id: "x" }, signal });

void client.call("GET /api/v2/waves/{id}/window", {
  path: { id: "x" },
  query: {
    channel_id: "single",
    start_sample: 0,
    end_sample_exclusive: 1,
    dataset: "raw",
    quantity: "code",
  },
  signal,
});

void client.call("GET /api/v2/waves/{id}/window", {
  path: { id: "x" },
  query: {
    channel_id: "single",
    start_sample: 0,
    end_sample_exclusive: 1,
    dataset: "raw",
    // @ts-expect-error quantity 非法枚举
    quantity: "raw",
  },
  signal,
});

// @ts-expect-error 缺 idempotencyKey
void client.call("POST /api/v2/location/jobs", {
  body: {} as CallArgs<"POST /api/v2/location/jobs">["body"],
  signal,
});

// @ts-expect-error 缺 signal
void client.call("GET /api/v2/auth/me", {});

void callV1("GET /api/v1/operations/fault-records", { signal, query: {} });

// @ts-expect-error fault-records 不得带 operatorToken
void callV1("GET /api/v1/operations/fault-records", { operatorToken: "x", signal, query: {} });

void callV1("POST /api/v1/parameters/{table_id}", {
  path: { table_id: "device_settings" },
  body: { record: {} },
  operatorToken: "op",
  signal,
});
