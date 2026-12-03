# The laravel-wasi host

`host/core` is a library, and for now a small binary, that serves a `wasi:http` component built with
`laravel::main!` on Wasmtime.

```sh
cargo build --release -p laravel-wasi-host-core
laravel-wasi-host app.wasm --listen 127.0.0.1:8000 --network --env APP_KEY=base64:... --env DATABASE_URL=postgres://...
```

| Option | Default | What it limits |
|---|---|---|
| `--memory-limit <MiB>` | 512 | An instance's linear memory. Growth past it is refused, and the request is answered `500`. |
| `--request-timeout <seconds>` | 30 | A request, its instance's boot included. Past it the request is answered `504` and the instance is dropped, whether the guest was computing or waiting. A streamed response, such as server-sent events, is cut off when it is reached. |
| `--idle-timeout <seconds>` | 60 | How long an instance waits for its next request. |
| `--requests-per-instance <n>` | 1 | How many requests an instance answers, one at a time. With more than one, statics such as the booted application and its connection pool are kept between requests. |
| `--concurrent-requests <n>` | 64 | Requests answered at once. The rest wait, and the wait counts against their timeout. |
| `--shutdown-timeout <seconds>` | 30 | On `SIGTERM` or ctrl-c the host stops accepting and lets requests in flight finish for this long. |

The guest gets only the environment named with `--env`, plus `LARAVEL_CLIENT_ADDR_HEADER`, which names
the header (`laravel-client-addr`) the host writes the peer's address in. Sockets and name lookups
need `--network`.

Not here yet: providers and the outbound allow-list (E3), cron and queue triggers (E4), static
files from `public/`, `laravel.toml` and the `laravel-wasi` command line (E5, E6), and pooling
across instances (C4). Requests through `wasi:http`'s outgoing handler are not restricted.
