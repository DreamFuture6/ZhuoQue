# 软件 KVM 的 Windows 麦克风接收方案

目标是让会议、录音等普通应用能直接选择远端麦克风，同时避免将麦克风声音送到本机扬声器。主控端和被控端都能做接收端。

**可以去掉对 VB-CABLE 这个特定产品的依赖。** 如果要求通用应用能选到独立的录音设备，优先复用接收机上已有的虚拟音频设备。若希望用户只需安装桌雀的组件，可单独提供签名的虚拟麦克风驱动。仅发送麦克风或接收扬声器的机器无需安装该驱动。

## 现有依赖在哪里

- [Windows 的 Sink::open](../src/platform/windows/record/stream.rs) 将扬声器数据送给默认播放设备。麦克风数据只写入名称匹配 `CABLE Input` 的播放端，会议软件从配对的 `CABLE Output` 录音。只安装其他品牌的设备，当前代码仍会报找不到设备。
- [Linux 接收端](../src/platform/linux/stream.rs) 已用 `module-null-sink` 和 `module-remap-source` 创建虚拟音源，关闭时卸载。无需调整。
- [KVM 路由](../src/settings/kvm/audio.rs) 已在主控端混合多个入口，出口只收一份音频。接收机只需一个虚拟录音端点，无需为每个入口创建驱动实例。

## 为什么通用麦克风需要录音端点

Windows 的[音频端点生成服务](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/audio-endpoint-builder-algorithm)根据音频驱动暴露的接口和拓扑创建录音设备。[WASAPI 环回采集](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording)能读取播放设备的混音，[APO 音频处理](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/audio-processing-object-architecture)能处理已有音频流。两者都无法单独注册一个独立的系统麦克风。声卡的“立体声混音”还可能混入通知声和会议回声。

在 Windows 10/11 公开支持的接口中，未找到同时满足无现成端点、无需安装驱动、无需目标应用配合这三个条件的通用方案。

## 可选方案

| 方案 | 接收端的变化 | 适用范围和代价 |
| --- | --- | --- |
| 复用现有虚拟线缆 | 仅改设备识别和选择，继续用 WASAPI 写入 | 改动最小。需验证播放端与录音端配对，以及应用是否显示该录音设备。 |
| 自有虚拟麦克风 | 安装一个签名的 WaveRT 录音驱动，由桌雀直接写入 PCM | 能统一设备名，按需启用，无需额外常驻混音程序。需维护驱动、签名、升级和卸载。 |
| 商用驱动 SDK | 通过厂商接口向虚拟录音设备送入网络音频 | [Thesycon TVirtAudio](https://www.thesycon.de/eng/virtual_audiodriver.shtml)明确支持此路径。需确认报价、签名交付和再分发条款，仍需安装驱动。 |
| 目标应用插件 | 通过本地管道把 PCM 交给应用，例如 [OBS 音频源插件](https://docs.obsproject.com/backend-design) | 免装音频驱动，只在接入插件的应用内可用，其他会议软件看不到系统麦克风。 |

**最小改动路径**是保留现有 VB-CABLE 兼容性，再识别经过验证的其他虚拟设备。仅有一对时自动使用，多对时保存用户选定的[设备端点 ID](https://learn.microsoft.com/en-us/windows/win32/api/mmdeviceapi/nf-mmdeviceapi-immdevice-getid)。重连时核对设备，缺失时停止该路并提示，避免把语音送到物理扬声器。无需新增音频转发进程。

可用另一家厂商的 [Virtual Audio Cable Lite](https://vac.muzychenko.net/en/download.htm) 做家庭环境的可行性验证。其上限为一条线缆、48 kHz、16 位、双声道，与桌雀当前格式相符。但厂商限制了客户端数量，不提供麦克风类型线路，且免费许可仅覆盖与收入无关的私人家庭用途。需要验证会议软件对线路输入的兼容性，不宜作为默认随包方案。

**独立发行路径**可从微软 [SysVAD](https://github.com/microsoft/Windows-driver-samples/blob/main/audio/sysvad/README.md) 样例评估只暴露录音端的 [WaveRT](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/introducing-the-wavert-port-driver) 驱动。[MicyWMD](https://github.com/Mithronn/MicyWMD) 可供参考用户态写入 PCM 的做法。网络、解密和混音留在桌雀进程。驱动只接收授权进程写入的音频，使用有界环形缓冲，缺帧补静音、积压丢旧帧，断连后清空，验证两机时钟漂移。样例离正式发行还有距离，需评估 [微软驱动签名与兼容性测试](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings)。不建议向用户分发要求关闭安全启动的[未签名方案](https://github.com/1elevenop/Echoline)。

## 资源占用和验证

以下数字由代码推算，尚无同机 CPU、功耗或延迟实测。

- 每路 PCM 每 20 毫秒一帧，每帧 3,840 字节。每秒 192,000 字节，即 1.536 Mbit/s，另有协议和加密开销。只换接收驱动不会减少网络流量。
- 每个远端入口的队列最多容纳三帧，音频净载荷共 11,520 字节。若自有驱动使用 40 至 60 毫秒双声道环形缓冲，需额外 7,680 至 11,520 字节。缓冲容量无法代表总内存或端到端延迟。
- 单个本机入口读不到完整帧时会休眠 4 毫秒再试。可优先对比 [WASAPI 事件驱动采集](https://learn.microsoft.com/en-us/windows/win32/coreaudio/capturesharedeventdriven)，观察空闲唤醒能否减少。保留多入口每 20 毫秒的混音节奏。

建议在同一台接收机上以现有 VB-CABLE 为基线，固定采样格式、发送端和网络，分别测试路由关闭、已连接但应用未录音、单入口录音、四入口混音，每项运行 10 分钟。记录桌雀、`audiodg.exe` 和系统的 CPU、线程唤醒、内存及整机功耗，用已知音频脉冲测接收延迟的中位数和第 95 百分位，统计断音与时间漂移。再验证会议软件和录音机同时打开、睡眠后重连、移除设备和切换出口时不会外放语音。只有在相同条件下比较这些结果，才能判断替代方案是否更省资源。
