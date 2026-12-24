# XABCIO

[简体中文](README.md) · [Agent guide](web/llms.txt) · [OpenAPI](web/openapi.json)

XABCIO is an HTTP and TCP gateway built on [Pingora](https://github.com/cloudflare/pingora). One Rust binary includes the proxy, the web console and an optional control plane. Run it on a single machine or manage several nodes from one console.

The console opens in Chinese by default. Select **EN** in the upper-right corner of the sign-in dialog or console to switch to English. Select **中文** to switch back. Your browser remembers the language, and switching preserves the selected node, filters and unsaved configuration.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/console-dark.png">
  <img alt="XABCIO console showing three local test nodes, their routes and request counts" src="docs/console.png">
</picture>

## IP access control

Open an HTTP or TCP rule and expand **IP access control**. Owners can specify IPv4 and IPv6 addresses or CIDR blocks. Deny takes precedence. An empty allowlist permits all other sources. HTTP checks the client IP and also blocks denied direct peers, including shared CDN addresses. TCP checks only the direct peer for new connections. HTTP edits apply to one rule by default. To replace both lists across existing rules for the same primary host on this node, opt in and review the affected paths and aliases before publishing. ACME challenge rules are excluded from site-wide edits.

## TCP forwarding

Use `[[streams]]` for raw TCP and TLS passthrough on dedicated listeners. An optional exact SNI name selects the backend from the initial TLS ClientHello. The backend handles TLS. Owners can add, edit and remove listeners under **Routes → TCP**, through the API or in TOML. Changes apply to new connections. Existing tunnels keep their original rules. Domain-scoped keys cannot read or change TCP rules. See the [loopback example](examples/streams.toml) and [TCP reference in Chinese](docs/streams.md).

## Load balancing

Round robin is the default. For long-lived traffic, set `policy.balance = "least_active"` on an HTTP route or `balance = "least_active"` on a TCP rule. Each rule counts in-flight requests or open connections per upstream address. Ties rotate. HTTP requests are never replayed. If a TCP connection fails to open, the gateway can try one other address within the original connect timeout. An established tunnel stays on its original upstream.

## Try it locally

Use a current stable Rust toolchain on macOS or Linux with a C compiler, CMake, Make and Perl. The first build compiles OpenSSL. The example serves a local response on loopback and requires no backend or DNS changes.

```sh
git clone https://github.com/xabcos/xabcio.git
cd xabcio
cargo build --release --locked
cp -n examples/quickstart.toml xabcio.toml
./target/release/xabcio check
./target/release/xabcio run
```

In another terminal, request the exact path with its configured host.

```sh
curl -i -H 'Host: api.example.com' http://127.0.0.1:8180/health
```

Expect `204 No Content`. Open the [local console](http://127.0.0.1:9080) to inspect the route and its request count. The console is in Chinese. To proxy traffic, add a route with your own upstream addresses or adapt [the reverse proxy example](xabcio.example.toml).

Local processes can reach the standalone admin API without credentials by default. On shared machines, set `XABCIO_ADMIN_TOKEN` to a random secret before starting the gateway. Use a dedicated TLS hostname for remote access.

## How it works

- `xabcio run` reads a local TOML file. Publishing a valid route change swaps the active configuration while in-flight requests keep their existing routes.
- `xabcio node` forwards requests from its local snapshot. It supports downstream HTTP/2, TLS, SSE and WebSockets. A node continues forwarding if its connection to Control drops.
- `xabcio control` manages identities, change previews, publication, rollback and audit history in an embedded redb database. Nodes initiate the connection over mutual TLS.
- The console groups rules by node and primary hostname. Expand a site to see its rules in matching order. The add button inherits only the primary hostname. Rule IDs, configuration order and the agent API stay unchanged.
- [Scoped agent keys](docs/control.md#上游授权) can discover trusted services by node and domain. Owners can edit permissions in place without distributing a new key. Operators can publish trusted bindings and submit other addresses for owner review. See the [agent guide](web/llms.txt).

Read the [routing reference](docs/routing.md), [deployment guide](deploy/README.md), [multi-node guide](docs/control.md) and [benchmark notes](docs/performance.md) in Chinese.

## Run the tests

After the release build, use Python 3, OpenSSL and an HTTP/2-capable curl for the integration tests. They use temporary credentials and loopback listeners.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 tests/gateway.py target/release/xabcio
CHECK_DOCS=1 python3 tests/fleet.py target/release/xabcio
python3 tests/upgrade.py target/release/xabcio
```

The last command checks connection draining. On Linux with a user systemd instance, add `--systemd` to test listener handoff between processes.

## Rolling deployments

CI builds and tests the Linux binary. The [manual workflow](.github/workflows/deploy.yml) and `deploy/rollout` preflight the selected nodes before switching them one at a time. Start with `deploy/rollout status` and `deploy/rollout plan`. See the [deployment guide](deploy/rollout.md) for inventory, credentials and rollback.

[Contributing](CONTRIBUTING.md) · [Report a security issue privately](SECURITY.md)

## License

XABCIO is licensed under the [Apache License 2.0](LICENSE) (`Apache-2.0`).
