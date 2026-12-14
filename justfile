components := "realtime"

# List all available recipes.
list:
    @just --list --unsorted

[private]
_run action *targets:
    #!/usr/bin/env bash
    set -euo pipefail
    targets="{{targets}}"
    if [ -z "$targets" ]; then
        targets="{{components}}"
    fi
    pids=()
    for t in $targets; do
        just "_{{action}}-$t" &
        pids+=($!)
    done
    wait "${pids[@]}"

# Run one or more components in dev mode (parallel). Defaults to all.
dev *targets:
    just _run dev {{targets}}

# Lint one or more components (parallel). Defaults to all.
lint *targets:
    just _run lint {{targets}}

# Format one or more components (parallel). Defaults to all.
fmt *targets:
    just _run fmt {{targets}}

# Build the Docker image of one or more components (parallel), tagged `shallabuf-<component>:local`. Defaults to all.
image *targets:
    just _run image {{targets}}

# crates/realtime
[private]
_dev-realtime:
    systemfd --no-pid -s http::8000 -- cargo watch -x 'run -p realtime'

[private]
_lint-realtime:
    cargo clippy -p realtime --all-targets --all-features -- -D warnings

[private]
_fmt-realtime:
    cargo clippy -p realtime --all-targets --all-features --fix --allow-dirty --allow-staged -- -D warnings
    cargo fmt -p realtime

# The SDK's e2e tests run this image: rebuild it after changing the service.
[private]
_image-realtime:
    docker buildx build --allow network.host --build-arg PKG=realtime -f crates/realtime/Dockerfile -t shallabuf-realtime:local --load .
