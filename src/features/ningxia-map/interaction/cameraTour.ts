/** 视场角与俯仰角是两个量。运镜用正弦，周期首尾的位置和速度连续。 */

export const TOUR_PERIOD_S = 45;
export const CAMERA_FOV_DEG = 24;
export const CAMERA_PITCH_DEG = 32;
export const TOUR_PITCH_AMP_DEG = 0;
export const TOUR_YAW_AMP_RAD = 0;
export const TOUR_DOLLY = 0;
export const TOUR_HORIZONTAL_AMPLITUDE = 4;

export type PauseState = {
  userPaused: boolean;
  detailPaused: boolean;
  hidden: boolean;
  reducedMotion: boolean;
};

export type TourPose = {
  signal: number;
  pitchDeg: number;
  yawAmp: number;
  dolly: number;
  horizontal: number;
};

export function isTourRunning(state: PauseState): boolean {
  return !state.userPaused && !state.detailPaused && !state.hidden && !state.reducedMotion;
}

/** 关闭详情只清详情暂停，不改用户已经按下的暂停。 */
export function closeDetail(state: PauseState): PauseState {
  return { ...state, detailPaused: false };
}

export function tourSignal(elapsedS: number): number {
  const turns = elapsedS / TOUR_PERIOD_S;
  const wrapped = turns - Math.floor(turns);
  return Math.sin(2 * Math.PI * wrapped);
}

export function poseAt(elapsedS: number): TourPose {
  const signal = tourSignal(elapsedS);
  return {
    signal,
    pitchDeg: CAMERA_PITCH_DEG + signal * TOUR_PITCH_AMP_DEG,
    yawAmp: TOUR_YAW_AMP_RAD === 0 ? 0 : signal * TOUR_YAW_AMP_RAD,
    dolly: TOUR_DOLLY === 0 ? 0 : signal * TOUR_DOLLY,
    horizontal: signal * TOUR_HORIZONTAL_AMPLITUDE,
  };
}
