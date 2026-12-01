/** 一次地图挂载的加载代次。渲染器数量与模型回调分开计数。 */

export type LoadPhase = "idle" | "loading" | "ready" | "error";
export type AttachDecision = "attach" | "discard";
export type RendererClaim = "created" | "reused";

export class StageSession {
  generation = 0;
  disposed = false;
  phase: LoadPhase = "idle";
  private renderersLive = 0;
  rendererCreations = 0;

  beginLoad(): number {
    if (this.disposed) return this.generation;
    this.generation += 1;
    this.phase = "loading";
    return this.generation;
  }

  /** 只有当前代次、仍在加载、且未卸载时，才允许把模型放进场景。 */
  decide(generation: number): AttachDecision {
    if (this.disposed || generation !== this.generation || this.phase !== "loading") return "discard";
    return "attach";
  }

  markReady(generation: number): boolean {
    if (this.decide(generation) !== "attach") return false;
    this.phase = "ready";
    return true;
  }

  markError(generation: number): boolean {
    if (this.decide(generation) !== "attach") return false;
    this.phase = "error";
    return true;
  }

  /** 失败后才重试。新代次不增加渲染器。加载进行中或已卸载时拒绝。 */
  retry(): number | null {
    if (this.disposed || this.phase !== "error") return null;
    return this.beginLoad();
  }

  acquireRenderer(): RendererClaim {
    if (this.renderersLive >= 1) return "reused";
    this.renderersLive = 1;
    this.rendererCreations += 1;
    return "created";
  }

  releaseRenderer(): void {
    this.renderersLive = 0;
  }

  dispose(): void {
    this.disposed = true;
    this.generation += 1;
  }
}
