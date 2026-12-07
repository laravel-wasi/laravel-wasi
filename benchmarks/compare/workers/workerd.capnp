using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [ (name = "main", worker = .appWorker) ],
  sockets = [ ( name = "http", address = "127.0.0.1:18199", http = (), service = "main" ) ]
);

const appWorker :Workerd.Worker = (
  modules = [
    (name = "index.js", esModule = embed "build/index.js"),
    (name = "index_bg.wasm", wasm = embed "build/index_bg.wasm"),
  ],
  bindings = [
    (name = "APP_NAME", text = "Welcome to Laravel X WASI!"),
    (name = "APP_ENV", text = "production"),
    (name = "APP_DEBUG", text = "false"),
    (name = "APP_URL", text = "http://127.0.0.1:18199"),
    (name = "APP_KEY", text = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
    (name = "SESSION_DRIVER", text = "cookie"),
  ],
  compatibilityDate = "2025-09-01",
);
