# fusion-shm

[English](README.md)

面向 Apple Silicon 本机 Fusion 进程的共享内存媒体传输层：固定槽位匿名 POSIX 环形缓冲承载视频帧与 PCM 音频，Unix 域套接字传递控制消息与文件描述符（`SCM_RIGHTS`）。实现 `../architecture/osagent-optim-1226.md` §4 的 `FSHM0001` 协议。

单 Rust crate，三个链接目标：`rlib`（Rust 调用方）、`staticlib`（Go 网关经 cgo）、`cdylib`（`fusion_shm_py`，PyO3 abi3-py311）。

## 内存布局

- 视频池 32 × 8 MiB；音频池 128 × 64 KiB（由 `Layout` 统一校验上限）。
- 16 KiB 头部含 32 个 worker 表项；槽位描述符自 `0x4000` 起、每项 128 字节；arena 与槽位 stride 对齐 16 KiB。
- 每槽位一个 `AtomicU64`：代数 30 位 + 状态 2 位 + 32 位读者位图；写者以 Release 语义发布 `READY`，读者凭 CAS 带代数校验置位/清位。
- 写者槽位选择顺序：旧 epoch 槽位、游标槽位、硬 TTL 强占；被 pin 的活跃借用绝不会被覆写（发布返回 busy）。
- `reclaim_dead_worker` 清理死进程全部租约位；对象创建即 `shm_unlink`，最后一个 fd 关闭时由内核回收。

## 构建与测试

```sh
cargo test                      # 核心 lease/TTL/epoch 协议测试
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
cargo build --release           # 供 cgo 使用的 staticlib

maturin develop --release --features python   # 安装进激活的 venv
python -m pytest tests/         # 含 G1 跨进程门禁

cd tests/go && go test ./...    # 针对 libfusion_shm.a 的 cgo 绑定测试
```

G1（`tests/test_g1_gate.py`）：1 写 4 读 2000 帧 SHA-256 零撕裂校验，以及 SIGKILL 孤儿恢复。仅限 macOS（POSIX shm + SCM_RIGHTS）。

## API 速览

Python：

```python
ring = shm.ShmRing.create(slots, stride)
key = ring.publish(data, epoch, now_ms, ttl_ms)   # -> (slot, generation)
with ring.acquire(key, worker) as lease:          # 退出时自动释放 reader bit
    data = lease.read()      # pin 保护下拷贝；槽位被复用时抛 LeaseExpired
    with lease.view() as view:   # 零拷贝 memoryview，底层为只读 mmap
        ...                    # pin 期间写者得到 SlotBusy
ring.reclaim_dead_worker(worker)
```

`lease.view()` 以只读方式 mmap 共 ring，返回切到槽位 payload 的 memoryview，
无拷贝。view 打开期间 payload 保持 pin，写者得到 `SlotBusy` 而不是覆盖活跃字节。

Go（`tests/go` 封装 `include/fusion_shm.h` 的 C ABI）：`Create/Attach`、`Publish`、`Acquire`、`Read`、`Release`、`AdvanceEpoch`、`ReclaimDeadWorker`；错误码 0..4。

## 网关接入

`fusion-gateway` 通过 purego 在运行时加载同一 C ABI（`internal/media`），
保持其 CGO_ENABLED=0 构建策略。设 `FUSION_MEDIA_SHM=1` 与
`FUSION_SHM_DYLIB=target/release/libfusion_shm.dylib` 后，网关启动时创建
ring、持有 epoch 权威、并在 UDS EOF 时回收死 worker（`cargo build --release`
产出 dylib）。

## 已知限制

- 单槽位被 claim 2^30 次后 generation 回绕为 0；上一周期同值租约会误配（帧率下实际不可达）。
- `lease.read()` 仍为拷贝语义；仅 `view()` 是零拷贝。
- 槽位 `digest`/`checksum` 字段为协议保留，未使用。
