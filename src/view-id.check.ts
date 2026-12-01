import { setView, type ViewId } from "./app/nav.ts";

declare function paint(viewId: ViewId): void;

const current: ViewId = "fault";
const unknown = "login";

paint(current);
setView(current, unknown);

// @ts-expect-error 任意字符串不能当作 ViewId
paint(unknown);

// @ts-expect-error 九个字面量之外不能赋给 ViewId
const bad: ViewId = unknown;
void bad;
