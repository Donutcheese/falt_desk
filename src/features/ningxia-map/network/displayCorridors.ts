import {ACTIVE_LINES as NETWORK_LINES,ACTIVE_STATIONS as NETWORK_STATIONS} from './activeNetwork.ts';
/** 仅按演示站位的邻近区域归并显示，不改变真实端点与线路身份。 */
export function displayCorridors() {
 const parent=NETWORK_STATIONS.map((_,i)=>i);
 const find=(i:number):number=>parent[i]===i?i:(parent[i]=find(parent[i]!));
 for(let i=0;i<parent.length;i++)for(let j=0;j<i;j++) {
  const a=NETWORK_STATIONS[i]!,b=NETWORK_STATIONS[j]!;
  if(Math.hypot(a.lon-b.lon,a.lat-b.lat)<.32) parent[find(i)]=find(j);
 }
 const area=(id:string)=>find(NETWORK_STATIONS.findIndex(s=>s.rtu===id));
 const groups=new Map<string,typeof NETWORK_LINES>();
 const inside:typeof NETWORK_LINES=[];
 for(const line of NETWORK_LINES) {
  const a=area(line.m),b=area(line.n);
  if(a===b){inside.push(line);continue;}
  const key=[a,b].sort((x,y)=>x-y).join('/');
  const list=groups.get(key)??[];list.push(line);groups.set(key,list);
 }
 for(const line of inside) {
  const group=[...groups.values()].find(lines=>lines.some(l=>area(l.m)===area(line.m)||area(l.n)===area(line.m)));
  if(group)group.push(line);else groups.set(`local-${line.lineId}`,[line]);
 }
 return [...groups.values()];
}
