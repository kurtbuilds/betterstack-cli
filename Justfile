set next

# Run the CLI, e.g. `just run logs -l warn --since 1d`.
run *ARGS:
    cargo run -q -- $ARGS

build:
    cargo build --release

check:
    cargo check

test:
    cargo test

lint:
    cargo clippy -- -D warnings

install:
    cargo install --path .
