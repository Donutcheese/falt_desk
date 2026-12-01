"""只用于开发期生成 Python 权威对照；Rust 运行不调用此脚本。"""
from pathlib import Path
import sys
from types import SimpleNamespace
import numpy as np

root=Path(__file__).resolve().parents[7]
sys.path.insert(0,str(root/'offline_faultlocation'))
from algorithm.fault_location import AnalyzerConfig,Phase
from algorithm.single_end_location import locate_single_end_with_debug
from algorithm.single_end_location import _pchip_resample_5x_if_16384
from algorithm.two_end_location.temp2 import analyze_double_end

def recording(path):
    a=np.loadtxt(path,delimiter=',')
    return SimpleNamespace(data_a=a[:,3],data_b=a[:,3],data_c=a[:,3],data_length=len(a),year=2026,month=1,day=1,hour=0,minute=0,second=0,micro_second=0)
a=recording(root/'matlab/M1346.dat');b=recording(root/'matlab/M2346.dat')
z=np.array([float((i*37)%101-50) for i in range(16384)])
zr,_=_pchip_resample_5x_if_16384(z,625000)
print('pchip',[(i,zr[i]) for i in [0,1,7,5000,81918,81919]])
c=AnalyzerConfig(sampling_interval_ms=0.0016,line_length_km=1000,wave_speed_km_per_ms=299.79)
for name,r in [('single',locate_single_end_with_debug(a,c,Phase.A)),('double',analyze_double_end(a,b,c,Phase.A))]:
    print(name,r.result)
    if name=='single':
        print('heads',r.debug.initial_wave_idx,r.debug.second_wave_idx,'search',r.debug.search_start,r.debug.search_end)
        print('probes',[(i,r.debug.wavelet_signal[i],r.debug.reconstructed_signal[i],r.debug.envelope_signal[i]) for i in [5000,6000,10000,15000]])
    else: print('heads',r.a_head.sample_index,r.b_head.sample_index,r.timebase_mode,r.candidate_threshold_ratio)
