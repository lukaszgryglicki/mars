SHELL = /bin/sh
CARGO ?= cargo
JOBS ?= 4
TEST_THREADS ?= 2
PYTHON ?= python3
ARGS ?=
BUILD_PATH = $(HOME)/.cargo/bin:$(PATH):/opt/homebrew/bin:/usr/local/bin
BINARY = target/release/marsrover

all: test build

build: release

release:
	PATH="$(BUILD_PATH)" $(CARGO) build --locked --release -j $(JOBS)
	@echo "built $(BINARY): play with ./$(BINARY) play, all options with ./$(BINARY) help"

debug:
	PATH="$(BUILD_PATH)" $(CARGO) build --locked -j $(JOBS)

# Plays the game: make run ARGS="--new --lon 137.4417 --lat -4.5895 --random-level 0.755"
run: release
	./$(BINARY) play $(ARGS)

# Walks through the menus, console pages, camera modes, map layers and a blackout without a window, checks and times them, writes the pictures to shots/selftest.
selftest: release
	./$(BINARY) selftest --out shots/selftest

# Downloads the planetary data (about 63 GB) into ./data (or $MARS_DATA); 5 m CTX tiles are fetched later, on demand, while playing.
# make data ARGS="--list" shows what is there and what is missing; ARGS="--data DIR" picks the folder; run it again to resume.
data:
	$(PYTHON) tools/fetch_data.py $(ARGS)

test:
	PATH="$(BUILD_PATH)" RUST_TEST_THREADS=$(TEST_THREADS) $(CARGO) test --locked -j $(JOBS)

lint:
	PATH="$(BUILD_PATH)" $(CARGO) clippy --locked --all-targets -j $(JOBS)

clean:
	PATH="$(BUILD_PATH)" $(CARGO) clean

.PHONY: all build release debug run selftest data test lint clean
