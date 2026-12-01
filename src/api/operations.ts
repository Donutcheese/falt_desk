import type { Client, CallArgs } from "./client.ts";
import type { V2OperationKey } from "../../../contracts/types/v2.ts";

/** 冻结 OpenAPI V2 的类型化薄封装；backend 未实现的路由调用后仍抛 ApiError。 */
export function createOperations(client: Client) {
  return {
    call<K extends V2OperationKey>(key: K, args: CallArgs<K>) {
      return client.call(key, args);
    },
    listWaves(args: CallArgs<"GET /api/v2/waves">) {
      return client.call("GET /api/v2/waves", args);
    },
    getWaveMetadata(args: CallArgs<"GET /api/v2/waves/{id}">) {
      return client.call("GET /api/v2/waves/{id}", args);
    },
    getWaveWindow(args: CallArgs<"GET /api/v2/waves/{id}/window">) {
      return client.call("GET /api/v2/waves/{id}/window", args);
    },
    getWaveSamples(args: CallArgs<"GET /api/v2/waves/{id}/samples">) {
      return client.call("GET /api/v2/waves/{id}/samples", args);
    },
    login(args: CallArgs<"POST /api/v2/auth/login">) {
      return client.call("POST /api/v2/auth/login", args);
    },
    logout(args: CallArgs<"POST /api/v2/auth/logout">) {
      return client.call("POST /api/v2/auth/logout", args);
    },
    me(args: CallArgs<"GET /api/v2/auth/me">) {
      return client.call("GET /api/v2/auth/me", args);
    },
    getFault(args: CallArgs<"GET /api/v2/faults/{id}">) {
      return client.call("GET /api/v2/faults/{id}", args);
    },
    createFaultReview(args: CallArgs<"POST /api/v2/faults/{id}/reviews">) {
      return client.call("POST /api/v2/faults/{id}/reviews", args);
    },
    createLocationJob(args: CallArgs<"POST /api/v2/location/jobs">) {
      return client.call("POST /api/v2/location/jobs", args);
    },
    createFilterJob(args: CallArgs<"POST /api/v2/filters/jobs">) {
      return client.call("POST /api/v2/filters/jobs", args);
    },
    getJob(args: CallArgs<"GET /api/v2/jobs/{id}">) {
      return client.call("GET /api/v2/jobs/{id}", args);
    },
    createExport(args: CallArgs<"POST /api/v2/exports">) {
      return client.call("POST /api/v2/exports", args);
    },
    getTopology(args: CallArgs<"GET /api/v2/topology">) {
      return client.call("GET /api/v2/topology", args);
    },
    putTopology(args: CallArgs<"PUT /api/v2/topology">) {
      return client.call("PUT /api/v2/topology", args);
    },
    callBlob: client.callBlob.bind(client),
  };
}

export type Operations = ReturnType<typeof createOperations>;
