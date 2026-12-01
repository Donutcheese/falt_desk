# ALG-PRJ-0722 Rust 迁移说明

权威行为：offline_faultlocation/ALG-PRJ-0722/alg_prj_0722/pipeline.py::analyze_current_data、enhanced.py、signal.py、bdwtf3.py。迁移目标为当前 Python 安全重构管线，不宣称等价于历史 C++ Zhgzcj 全部产品行为。

- core.rs：三相处理、SDB和可靠性、C++弱选相先验、多阈值双端候选及评分、四类SDB校正分支、单端多特征反射候选和极性配对。
- signal.rs：自然三次样条、形态学、高斯小波、C++ BdWTF3、双向均值包络、Teager、AIC、50Hz变化点、参考Wiener、NLMS、GCC-SCOT、ZNCC。
- ../enhanced.rs：配置验证、自动或指定相别、单双端选择、候选距离/歧义及绘图序列。

Recording已给出实际有效样点和采样间隔，因此不重复读取GPS频率；trigger_ms必须相对同一基准。距离以km，时间以ms。严格拒绝双端越界，不clamp。单端长度0表示未知，禁用L-d和整线反射配对。

与Python一样，增强管线不使用经典算法的first_wave_sigma和search_window_us；波速采用调用方明确配置，不调用未进入Python GUI管线的velocity类型映射。未迁移Python中无调用的旧_process/refine_aic/locate_fault_point_cpp等旁路助手；当前GUI有效计算路径全部在Rust内执行，不启动Python或C++。

绘图markers是对应values内的局部下标，start_index为裁剪起点；每条序列带自身采样间隔。为避免恶意或错误采样率耗尽内存，处理点数超过2621440点时返回中文错误，此上限是Rust附加保护。

## 验证

运行 cargo test -p algorithms enhanced。黄金文件由generate_goldens.py读取权威Python生成，Rust测试只读取固定JSON，无Python运行依赖。

11个端到端案例覆盖1MHz/5MHz、单双端、自动相别、低/混合/高SDB、未知长度和实际demo的单端及M/N双端（含绝对头时差）；额外5组指定SDB的独立校正黄金覆盖高SDB不校正/AIC、中SDB TEO、低SDB GCC、混合ZNCC。逐点黄金覆盖所有主要信号算子。物理单测覆盖距离0/L/负值/超长、端点互换、极性配对、整线往返可观测/不可观测和未知长度。

真实demo并无有效故障距离真值，本测试证明Python/Rust计算一致，不能证明现场测距准确率。float32波形路径及float64累计/FFT采用不同数学库，逐点信号使用小数值容差；当前端到端样本的相别、波头索引、候选顺序、距离和歧义均匹配。


