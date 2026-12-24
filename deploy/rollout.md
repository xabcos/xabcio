# 逐台发布

`CI` 在 Linux x86_64 上构建和验证网关。拉取请求只跑检查。向 `main` 推送或手动运行主分支 CI 会保存测试过的二进制、提交号和 SHA-256 校验文件，保留 30 天。日常提交不会切换生产流量。

发布有两个入口，都执行 `deploy/rollout`。本机通过 SSH 连接服务器，GitHub Actions 可以通过受保护的 `production` 环境手动发布。两种方式都只分发二进制。主机上的 TOML、管理密钥、证书、服务文件和重载脚本由运维人员单独管理。

## 从本机发布

在仓库根目录使用 Python 3.9+、OpenSSH 和已登录的 GitHub CLI。清单默认位于 `~/.config/xabcio/hosts`，权限设为 600，第一行必须是同时运行 Control 的节点。第一列与 Control 登记的节点 ID 一致。后续顺序就是切换顺序。每行第三列指定 Linux 主机设置低端口能力的方式，省略时为 `sudo`。

```text
control ops@control.example.com docker
east    ops@east.example.com    docker
west    ops@west.example.com    docker
```

先核对每台 SSH 主机的公钥指纹，使用固定的 known_hosts。不要把真实清单、SSH 私钥或生产环境文件提交到仓库。

```sh
deploy/rollout status
deploy/rollout plan
deploy/rollout apply --target control
deploy/rollout apply
```

- `status` 只读检查目录权限、systemd 当前加载的服务、程序版本、路由和上游健康，并与 Control 的在线记录核对。
- `plan` 默认下载当前 HEAD 在主分支成功通过 CI 的产物，按提交号缓存在 `target/releases/`。传输和校验过程会在每台目标机建立临时文件，结束时清理。预演不会创建 `xabcio.next` 或重载服务。
- `apply` 自带完整预检。可先选一台观察，再执行全量操作。相同 SHA-256 的节点会跳过二进制交接。节点选择使用 ID，默认值 `all` 按清单顺序执行。
- 已下载的可信发布包可用 `deploy/rollout plan --dist /path/to/dist` 检查，将 `plan` 换成 `apply` 即可部署。指定目录时由操作者核实来源，目录内至少有 `xabcio` 和格式为 `<SHA-256>  xabcio` 的 `SHA256SUMS`。本地校验摘要只能检测文件变化。

## 从 GitHub Actions 发布

1. 在仓库 [Environments](https://github.com/xabcos/xabcio/settings/environments) 创建 `production`，限制仅 `main` 可发布。按团队需要设置[部署审批](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments)。
2. 将上面的清单、专用 SSH 部署私钥、经核对的 SSH 主机公钥记录分别保存为环境密钥 `XABCIO_HOSTS`、`XABCIO_SSH_KEY` 和 `XABCIO_KNOWN_HOSTS`。仅给部署身份所需权限。运行器需能访问所有目标的 SSH 端口。私网部署可以直接使用本机入口，无需把节点 SSH 端口开放给公网。
3. 在 [Roll out XABCIO](https://github.com/xabcos/xabcio/actions/workflows/deploy.yml) 选择 `main` 和 `Run workflow`。先选 `plan`，确认后选 `apply`。在 `scope` 中选 `first` 仅发布清单首台，选 `all` 按清单顺序发布。分批发布或回退时请在每次运行中填写同一个完整提交 SHA。
4. 仅从主分支上成功完成的推送或手动 CI 获取产物。构建未完成、已过期或摘要不匹配时中止。发布任务串行执行，运行中的发布不会被下一个发布自动取消。

### 发布日志与隐私

GitHub Actions 的运行时间、输入和日志可能公开。工作流用 `scope` 取代旧的 `target` 输入。通过 API 调用时同样传 `first` 或 `all`。指定其他单台节点时在本机使用 `deploy/rollout apply --target east`。请勿把节点名或地址填入工作流输入。

Actions 中的发布脚本只输出构建标识和整体结果，失败时说明出错阶段。耗时仍会随部署规模变化。在可信终端运行 `deploy/rollout status` 查看逐台详细信息。若交接或检查失败，先核对已生效的版本，再决定如何恢复。

切换仓库可见性前，请检查[历史运行日志](https://docs.github.com/en/actions/how-tos/monitor-workflows/use-workflow-run-logs)和产物。新版脚本不会修改历史记录。移除含敏感数据的内容，撤销并轮换任何曾经暴露的凭据。

## Linux 节点准备

使用[随附的用户级 systemd 服务](README.md#受管-node-热升级)，目录为 `~/0/xabcio`，需要 Python 3.9+、pidfd、可用的用户级 systemd 和可写的私有 `run/` 目录。服务使用标准文件名、`admin.env` 中的管理密钥和默认的 Control 套接字、数据库位置。检查主机上的 `reload` 与当前仓库一致。需升级脚本、配置格式或服务单元时先单独评估兼容性。

各节点共用相同的运行目录结构。证书和配置按节点独立维护。源码、编译缓存和一次性迁移工具放在运行目录之外。

| 用途 | 文件或目录 |
|---|---|
| 所有节点 | `xabcio`、`reload`、`xabcio.toml`、`node.toml`、`admin.env`、`run/` |
| Control | `control.toml`、`data/xabcio.redb`、`run/control.sock`、`backup/` |
| 按需配置 | `pki/`、`certs/`、证书续期和专用链路脚本 |

运行目录、`run/` 及 Control 的 `data/`、`backup/` 应归服务用户所有并设为 0700，`admin.env` 设为 0600。`xabcio` 和 `reload` 使用可执行的普通文件，禁止组和其他用户写入。服务文件统一安装到 `~/.config/systemd/user/`。预检核对生效的工作目录、启动命令、环境文件、Node 重载与进程管理设置。可通过 systemd drop-in 补充节点专属依赖。

若现有程序没有文件能力，发布时不会调用提权工具。若现有程序持有 `cap_net_bind_service=ep`，新程序必须保留相同能力。支持下列两种方式。

- `sudo` 使用非交互式 `/usr/sbin/setcap`，由管理员预先配置授权。不要开放任意 sudo 命令。
- `docker` 仅适用于已经获准使用生产 Docker 的 Linux 服务账户。预先在这些服务器上用 `deploy/setcap.Dockerfile` 构建专用镜像 `xabcio-setcap:1`。以下命令只在目标 Linux 主机执行。

```sh
docker build -t xabcio-setcap:1 - < deploy/setcap.Dockerfile
```

运行辅助镜像时禁用网络、禁止拉取、根文件系统只读，仅授予 SETFCAP 并挂载单个临时文件。网关继续由 systemd 托管。不要为了使用此方式给普通账户新增 Docker 访问权限。

## 交接与故障处理

所有目标先锁定发布、比对磁盘和进程中的配置、检查健康、校验二进制并执行 `check`。预检并行，任一失败都不会开始切换。临时文件通过硬链接放入 `xabcio.next`，由 `systemctl --user reload xabcio-node` 完成监听交接。旧进程保留已有连接，超过服务的退出宽限期仍可能断开。随附服务默认 600 秒。

Linux 上的受管 Node 从 0.2.7 起在本机 `/api/state` 报告自身可执行文件的设备号和 inode，预检与磁盘文件比对。旧版使用 `/proc/<pid>/exe`。仅当旧版文件带有 Linux 文件能力且读取该链接遇到权限限制时，改为核对版本号。这种兼容检查无法区分同版本的两次构建。

即使多条路由指向同一地址，也要全部报告 `up`。使用 cgroup v2 时，若上一代 Node 仍在处理连接，升级和回退到其他二进制都需要等它退出。可用 `systemctl --user status xabcio-node` 核对进程，再重新执行预检。

Control 主机先交接 Node。若 Control 仍运行旧程序，系统会短暂停止 Control、备份已关闭的 redb 到 `backup/rollout-*/` 并启动新 Control。此时管理接口会短暂不可用，Node 继续转发。切换时须保证新旧版本的控制协议、数据库与配置兼容。发布会等待先前在线的节点恢复，核对新配置版本并观察 3 秒。出现进程异常、上游不可达、非预设的网关 5xx 或回执不符时停止后续切换。

从 0.2.7 开始，Node 本机 `/api/state` 会在有预设 5xx 响应时报告 `diagnostics.configured_5xx`。例如，维护页的 `policy.status = 503` 仍计入 `gateway_5xx`，发布检查只排除其中明确由配置返回的次数。旧版 Node 缺少该字段，检查仍按全部网关 5xx 执行。

## 发布后清理

`apply` 完成所选节点的交接与检查后，统一等待旧进程自然退出。整批共用 660 秒等待窗口，默认宽限期内新进程已接手流量。等待期间请保持发布终端连接。超时、节点状态变化或 Control 未确认版本时，发布流程会在清理前停止。清理不会终止连接、重启进程或自动回滚。

- 仅删除本次交接产生且文件身份和 SHA-256 均与原程序一致的 `xabcio.previous`。跳过交接时保留已有回退文件。
- 只有新建并确认 Control 快照的发布才会轮转快照。`backup/rollout-YYYYMMDD-HHMMSS/` 为发布流程专用，保留最近两份。仅处理归服务用户所有、权限私有、只含一个非空独立文件 `xabcio.redb` 的目录。其他归档请使用不同的名称。
- 清理逐台执行。中途失败时，已完成的清理不会撤销。手动执行 `systemctl --user reload` 不会触发这一步。

## 回退

发布中途失败时，已交接的节点会保留当前版本。先运行 `deploy/rollout status`，结合主机上的 `journalctl --user -u xabcio-node -u xabcio-control` 确认结果。不要盲目重启 Node。要回退时，在工作流中明确填写此前成功的兼容版本 SHA，或在本机执行以下命令。

```sh
deploy/artifact "$PREVIOUS_SHA" target/rollback
deploy/rollout plan --dist target/rollback --target east
deploy/rollout apply --dist target/rollback --target east
```

上一代仍在排空时，等待其退出再发起下一次交接。如果旧版不支持当前配置或 redb，请按[恢复说明](../docs/control.md#状态与恢复)单独处理。程序回退不会自动覆盖数据库、凭据或业务配置。
