/** 连续大场景的 1200ms cubic-bezier(.22,1,.36,1)，用牛顿法反解 X。 */

export const MOTION_MS = 1200;
export const BEZIER_X1 = 0.22;
export const BEZIER_X2 = 0.36;
export const BEZIER_Y1 = 1;
export const BEZIER_Y2 = 1;

export const VIEW_PANS = {
  home: [0, 0] as [number, number],
  fault: [0, 32] as [number, number],
  wave: [0, 64] as [number, number],
  result: [0, 96] as [number, number],
  device: [0, 128] as [number, number],
  topo: [0, 160] as [number, number],
  schema: [0, 192] as [number, number],
  user: [0, 224] as [number, number],
  admin: [0, 256] as [number, number],
  proto: [0, 288] as [number, number],
  report: [0, 320] as [number, number],
  ops: [0, 352] as [number, number],
  databases: [0, 384] as [number, number],
};

export type ViewId = keyof typeof VIEW_PANS;

function sampleBezier(t: number, p1: number, p2: number): number {
  const inv = 1 - t;
  return 3 * inv * inv * t * p1 + 3 * inv * t * t * p2 + t * t * t;
}

function sampleBezierDerivative(t: number, p1: number, p2: number): number {
  const inv = 1 - t;
  return 3 * inv * inv * p1 + 6 * inv * t * (p2 - p1) + 3 * t * t * (1 - p2);
}

export function solveBezierT(x: number): number {
  const clamped = Math.min(1, Math.max(0, x));
  let t = clamped;
  for (let index = 0; index < 8; index += 1) {
    const current = sampleBezier(t, BEZIER_X1, BEZIER_X2) - clamped;
    const slope = sampleBezierDerivative(t, BEZIER_X1, BEZIER_X2);
    if (Math.abs(slope) < 1e-6) break;
    t = Math.min(1, Math.max(0, t - current / slope));
  }
  return t;
}

export function easeProgress(linear: number): number {
  return sampleBezier(solveBezierT(linear), BEZIER_Y1, BEZIER_Y2);
}

export function panAt(from: [number, number], to: [number, number], elapsedMs: number, motion: boolean): [number, number] {
  if (!motion || elapsedMs >= MOTION_MS) return [to[0], to[1]];
  if (elapsedMs <= 0) return [from[0], from[1]];
  const eased = easeProgress(elapsedMs / MOTION_MS);
  return [from[0] + (to[0] - from[0]) * eased, from[1] + (to[1] - from[1]) * eased];
}

export function arrived(current: [number, number], target: [number, number]): boolean {
  return Math.abs(current[0] - target[0]) <= 0.01 && Math.abs(current[1] - target[1]) <= 0.01;
}

/** 仅判断切页插值；停留漂移由渲染组件低频调度。 */
export function shouldKeepDrawing(
  elapsedMs: number,
  motion: boolean,
  current: [number, number],
  target: [number, number],
): boolean {
  if (!motion || arrived(current, target)) return false;
  return elapsedMs < MOTION_MS;
}

export const FRAGMENT_SHADER = `
uniform vec2 pan; uniform float dark; uniform float time; varying vec2 fieldUv;
float pocket(vec2 q, vec2 c, vec2 scale){ vec2 d=(q-c)/scale; return exp(-dot(d,d)*1.8); }
void main(){
  vec2 screen=vec2(fieldUv.x,1.0-fieldUv.y);
  // 同一纵长场景：每页裁切高度 1，相邻窗口重叠 68%，只沿 Y 轴移动。
  vec2 q=vec2(screen.x,screen.y+pan.y*.01);
  q+=vec2(sin(q.y*2.2+time*.18),cos(q.x*2.4-time*.16))*.045;
  float blue=pocket(q,vec2(.12,.20),vec2(.85,1.0))+pocket(q,vec2(.80,2.65),vec2(.9,1.0));
  float green=pocket(q,vec2(.90,1.05),vec2(.78,1.10))+pocket(q,vec2(.10,3.75),vec2(.9,.95));
  float yellow=pocket(q,vec2(.18,1.95),vec2(.90,1.0));
  float lilac=pocket(q,vec2(.75,.65),vec2(.85,.7))+pocket(q,vec2(.35,3.2),vec2(.8,.75));
  float rose=pocket(q,vec2(.12,1.45),vec2(.8,.6))+pocket(q,vec2(.85,4.1),vec2(.8,.7));
  green*=.32; yellow*=.45;
  float mist=.65;
  float total=mist+blue+green+yellow+lilac+rose;
  vec3 lightColor=(vec3(.94,.95,.98)*mist+vec3(.67,.80,.94)*blue+vec3(.69,.83,.81)*green+vec3(.96,.86,.74)*yellow+vec3(.81,.76,.93)*lilac+vec3(.94,.79,.83)*rose)/total;
  vec3 ink=(vec3(.025,.065,.12)*blue+vec3(.015,.075,.065)*green+vec3(.085,.055,.035)*yellow+vec3(.08,.045,.13)*lilac+vec3(.10,.035,.065)*rose)/total;
  vec3 darkColor=vec3(.001,.003,.003)+ink*.85;
  vec3 color=mix(lightColor,darkColor,dark);
  gl_FragColor=vec4(color,1.0);
}`;

export const VERTEX_SHADER = `varying vec2 fieldUv; void main(){ fieldUv=uv; gl_Position=vec4(position.xy,0.0,1.0); }`;
