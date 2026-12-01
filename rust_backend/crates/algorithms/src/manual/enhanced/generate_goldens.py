# 仅在开发验证时运行；Rust运行期不读取Python或调用子进程。
from pathlib import Path
from types import SimpleNamespace
from dataclasses import replace
import sys,json
import numpy as np
ROOT=Path(__file__).resolve().parents[7]
sys.path[:0]=[str(ROOT/'offline_faultlocation'),str(ROOT/'offline_faultlocation/ALG-PRJ-0722')]
from alg_prj_0722 import analyze_current_data
from alg_prj_0722 import signal
from alg_prj_0722.bdwtf3 import bdwtf3_cpp
from alg_prj_0722.pipeline import _timestamp_ms
from alg_prj_0722.enhanced import process_phase,locate_phase_pair

def data(currents,dt):
    return SimpleNamespace(data_a=currents[0],data_b=currents[1],data_c=currents[2],data_length=len(currents[0]),gps_frequency=1000/dt,year=2026,month=11,day=16,hour=0,minute=0,second=0,micro_second=0)
def record(d):
    fs=float(d.gps_frequency);fs=fs*1000 if fs<100000 else fs
    return dict(currents=[list(map(float,getattr(d,'data_'+p)[:d.data_length])) for p in 'abc'],dt=1000/fs,trigger=_timestamp_ms(d)-946684800000.0)
def expected(a,b=None,length=1000):
    r=analyze_current_data(a,b,line_length_km=length)
    return dict(phase='ABC'.index(r.phase),distance=r.distance_from_a_km,first=r.first_index_a,second=r.second_index_a,bfirst=r.first_index_b,ambiguous=r.ambiguous,candidates=r.candidate_distances_km,branch=r.decision_branch)

cases=[]
for dt in [0.0002,0.001]:
    n=2048;x=np.arange(n,dtype=float)
    currents=[]
    for p in range(3):
        y=0.1*np.sin(x*0.17+p)
        for center,amp in [(600,1000*(p+1)),(900,-600*(p+1)),(1300,350*(p+1))]:y+=amp*np.exp(-((x-center)/7)**2)
        currents.append(y.astype(np.float32))
    a=data(currents,dt);b=data([np.roll(y,23) for y in currents],dt)
    for double in [False,True]:
        cases.append(dict(name=f'synthetic_{dt}_{double}',a=record(a),b=record(b) if double else None,length=1000,expected=expected(a,b if double else None)))
# 低、中、混合SDB分支使用固定随机源，保留Python实际分支。
rng=np.random.default_rng(42)
for scale_a,scale_b in [(0,0),(3,3),(10,0),(100,100)]:
    x=np.arange(2048,dtype=float)
    noise=rng.normal(size=2048).astype(np.float32)
    a0=(noise+scale_a*np.exp(-((x-600)/7)**2)).astype(np.float32)
    b0=(np.roll(noise,23)+scale_b*np.exp(-((x-623)/7)**2)).astype(np.float32)
    a=data([a0,a0*.7,a0*.3],.0002);b=data([b0,b0*.7,b0*.3],.0002)
    cases.append(dict(name=f'sdb_{scale_a}_{scale_b}',a=record(a),b=record(b),length=1000,expected=expected(a,b)))
# 未知线路长度不能生成L-d候选。
a=data(currents,.001)
cases.append(dict(name='unknown_length',a=record(a),b=None,length=0,expected=expected(a,length=0)))
# 真实录波保存解码后的有效电流，避免Rust测试引入解码器或依赖本机样本路径。
from decode import decode_all_file
files=sorted((ROOT/'data/demo数据').rglob('*.all'))
a=decode_all_file(files[0]);cases.append(dict(name=str(files[0].relative_to(ROOT)),a=record(a),b=None,length=1000,expected=expected(a)))
# 同时间同线路M/N真实双端；自动按文件名找到对端，不伪造端点顺序。
for af in files:
    if 'M' not in af.stem:continue
    prefix=af.stem.split('M')[0]
    matches=[f for f in files if f.stem.startswith(prefix+'N')]
    if matches:
        da=decode_all_file(af);db=decode_all_file(matches[0])
        cases.append(dict(name=str(af.relative_to(ROOT))+' / '+matches[0].name,a=record(da),b=record(db),length=1000,expected=expected(da,db)))
        break
# 中间信号逐点黄金向量，专门覆盖低SDB频域路径。
rng=np.random.default_rng(2035);x=rng.normal(size=600).astype(np.float32);r=np.roll(x,9)+rng.normal(scale=.2,size=600)
w=signal.reference_wiener_filter(x,r)
n=signal.nlms_filter(w,r,taps=48,step=.3)
primitive=dict(x=x.tolist(),reference=r.tolist(),gaussian=signal.gaussian_wavelet_detail(x).tolist(),wiener=w.tolist(),nlms=n.tolist(),gcc=signal.gcc_delay(n,r)[0],zncc=signal.zncc_delay(x,r,max_lag=80)[0],spline=signal.natural_cubic_resample([0,1,0,2],1e6).tolist())
bd,ba=bdwtf3_cpp(x,dtype=np.float32)
primitive.update(bd=bd.tolist(),ba=ba.tolist(),morphology=signal.morphology_open_close(x).tolist(),teager=signal.teager_energy(x).tolist(),envelope=signal.cpp_envelope(x).tolist())
# 人工指定SDB只用于独立覆盖四条校正路径，不改变输入信号。
base=cases[4]
a=data(base['a']['currents'],base['a']['dt']);b=data(base['b']['currents'],base['b']['dt'])
fa=process_phase(a,'A',.0002);fb=process_phase(b,'A',.0002)
branches=[]
for sa,sb in [(20,20),(10,10),(6,6),(3,3),(20,3)]:
    c=locate_phase_pair(a,b,replace(fa,sdb=sa),replace(fb,sdb=sb),1000,299.79)
    branches.append(dict(sa=sa,sb=sb,ia=c.index_a,ib=c.index_b,d=c.distance_a_km,branch=c.branch))
Path(__file__).with_name('golden.json').write_text(json.dumps(dict(cases=cases,primitive=primitive,branches=branches),ensure_ascii=False,separators=(',',':')),encoding='utf-8')
print('已生成',len(cases),'个端到端案例及',len(branches),'条校正分支黄金数据')


