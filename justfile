set windows-shell := ["powershell.exe", "-NoProfile", "-Command"]

binary := if os() == "windows" { "target/release/hustle_tracker.exe" } else { "target/release/hustle_tracker" }
daemon_binary := if os() == "windows" { "target/release/hustle_daemon.exe" } else { "target/release/hustle_daemon" }
pid_file := "daemon.pid"

default: help

help:
    @echo "Hustle Tracker (Embedded SQLite + Event-Driven Daemon)"
    @echo "======================================================"
    @echo ""
    @echo "  just build         - Build both release binaries"
    @echo "  just daemon-start  - Start background tracking daemon"
    @echo "  just daemon-stop   - Stop background tracking daemon"
    @echo "  just daemon-status - Check if daemon is running"
    @echo "  just view          - Open read-only TUI dashboard"
    @echo "  just test          - Run unit & integration tests"
    @echo "  just clean         - Clean cargo build artifacts"

build:
    cargo build --release --bins

build-daemon:
    cargo build --release --bin hustle_daemon

build-tui:
    cargo build --release --bin hustle_tracker

test:
    cargo test

daemon-start: build-daemon
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -f {{ pid_file }} ] && ps -p "$(cat {{ pid_file }})" > /dev/null 2>&1; then
        echo "Daemon already running (PID: $(cat {{ pid_file }}))"
        exit 0
    fi
    nohup ./{{ daemon_binary }} > daemon.log 2>&1 &
    echo $! > {{ pid_file }}
    echo "Daemon started (PID: $(cat {{ pid_file }}))"

daemon-stop:
    #!/usr/bin/env bash
    if [ ! -f {{ pid_file }} ]; then
        echo "Daemon not running (no PID file found)"
        exit 0
    fi
    kill "$(cat {{ pid_file }})" 2>/dev/null || true
    rm -f {{ pid_file }}
    echo "Daemon stopped"

daemon-status:
    #!/usr/bin/env bash
    if [ -f {{ pid_file }} ] && ps -p "$(cat {{ pid_file }})" > /dev/null 2>&1; then
        echo "Daemon is RUNNING (PID: $(cat {{ pid_file }}))"
    else
        echo "Daemon is NOT running"
        exit 1
    fi

view: build-tui
    ./{{ binary }}

clean:
    cargo clean
