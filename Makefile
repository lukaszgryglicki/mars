SHELL = /bin/sh
CARGO ?= cargo
RUSTFLAGS ?= -C target-cpu=native
JOBS ?= 4
TEST_THREADS ?= 2
PYTHON ?= python3
ARGS ?=
BUILD_PATH = $(HOME)/.cargo/bin:$(PATH):/opt/homebrew/bin:/usr/local/bin
BINARY = target/release/marsrover
STATIC_BINARY = target/static/marsrover
RELEASE_BUILD = export PATH="$(BUILD_PATH)" RUSTFLAGS="$(RUSTFLAGS)"; \
	case "$$(uname -m)" in arm64|aarch64) cpu=-mcpu=native;; *) cpu=-march=native;; esac; \
	case "$$RUSTFLAGS" in *target-cpu=native*) export CFLAGS="$${CFLAGS:-$$cpu}";; esac; \
	$(CARGO) build --locked -j $(JOBS)

all: test build

build: release

release:
	$(RELEASE_BUILD) --release
	@echo "built $(BINARY): play with ./$(BINARY) play, all options with ./$(BINARY) help"

static:
	$(RELEASE_BUILD) --profile static --features static
	@echo "built $(STATIC_BINARY): play with ./$(STATIC_BINARY) play, all options with ./$(STATIC_BINARY) help"

debug:
	PATH="$(BUILD_PATH)" $(CARGO) build --locked -j $(JOBS)

# Plays the game: make run ARGS="--new --lon 137.4417 --lat -4.5895 --random-level 0.755"
run: release
	./$(BINARY) play $(ARGS)

# Walks through the menus, console pages, camera modes, map layers and a blackout without a window, checks and times them, writes the pictures to shots/selftest.
selftest: release
	./$(BINARY) selftest --out shots/selftest

# Everything the game needs, from a fresh clone: downloads the planetary data (about 72 GB, 66 GB of it what the game cannot do well
# without) into ./data (or $MARS_DATA) and stores every raster image as JPEG XL (lossy for the pictures, lossless for the measurements;
# the original is deleted once its set is proven to give it back), which needs the game; then makes the maps of the bodies that are
# missing, incomplete or out of date (make_bodies.py --repair), downloads the 5 m CTX tiles of the 89 places of the New game list (81
# tiles, about 1.8 GB each to download, 0.3 GB each kept) and ends with check-data --all, which fails it when anything is still
# missing. Run it again at any time: it only fetches and makes what is missing.
# make data ARGS="--list" shows what is there and what is missing; ARGS="--data DIR" picks the folder; ARGS="--no-convert" keeps the
# rasters as they are downloaded; ARGS="dem sky" fetches only those files (without the maps and the tiles).
data: release
	$(PYTHON) tools/fetch_data.py $(ARGS)

ensure-data: release
	PATH="$(BUILD_PATH)" MARSROVER=./$(BINARY) RAYON_NUM_THREADS=$(JOBS) $(PYTHON) tools/ensure_data.py --jobs $(JOBS) $(ARGS)

# Makes the maps that the cameras show of the Sun, the planets and their larger moons at the highest zoom (./data/bodies/maps) from the
# pictures that `make data` fetched into ./data/bodies; ARGS="earth jupiter" makes only those. Python 3 with numpy, OpenCV, Pillow and
# SciPy is needed, and the game (the pictures are read from their JPEG XL sets with it); pictures still in their downloaded form
# (GeoTIFF, NetCDF) need the GDAL command-line tools gdal_translate and gdalinfo, with NetCDF support for Venus (it checks first).
bodies: release
	MARSROVER=./$(BINARY) $(PYTHON) tools/make_bodies.py $(ARGS)

# Stores the raster images that are still in ./data as JPEG XL sets (ARGS="--list" shows which, ARGS="--keep-source" keeps the originals).
convert: release
	./$(BINARY) convert-data $(ARGS)

# Which data files and tools are on this computer, what the game does without the missing ones, and how much is still to download.
check-data: release
	./$(BINARY) check-data $(ARGS)

# Whether the data is all there and sound: check-data --all (every file, every map of the bodies that bodies.json names, every
# sky survey tile that comes with the data, the 5 m tiles of every place of the New game list) and --verify (every chunk of every
# 5 m tile on this computer decoded; nothing else is decoded). Fails on anything missing or damaged and says how to get it again.
data-validation: release
	./$(BINARY) check-data --all --verify

# Deletes the whole data folder ($MARS_DATA or ./data), so that make data fetches and makes it all again: asks for CONFIRM=yes.
clean-data:
	@d="$(MARS_DATA)"; d="$${d:-data}"; \
	case "$$d" in /|/*/..|..|.) echo "refusing to delete $$d"; exit 1;; esac; \
	if [ "$(CONFIRM)" != "yes" ]; then du -sh "$$d" 2>/dev/null; echo "this deletes all of $$d (make data downloads it all again): make clean-data CONFIRM=yes"; exit 1; fi; \
	echo "rm -rf $$d"; rm -rf "$$d"

# The saved games of ./saves (or $MARS_SAVES; ARGS="--saves DIR" for another folder): the autosave of every game and the slots 1-20.
saves: release
	./$(BINARY) saves $(ARGS)

# Deletes every saved game (the autosaves and the slots 1-20); the preferences stay.
clean-saves: release
	./$(BINARY) saves --delete-all $(ARGS)

# All the tests, with a summary that tells the passes that checked something from the ones that were skipped for a missing
# prerequisite (the data, the libjxl tools, curl) and from the ignored ones. make test FILTER="ctx::" runs the tests with that in their name.
test:
	PATH="$(BUILD_PATH)" RUST_TEST_THREADS=$(TEST_THREADS) $(PYTHON) tools/test_report.py -j $(JOBS) -- $(FILTER)

# The real-data gate, for a computer that has the whole data set and the tools: green only when check-data finds everything and
# not one test was skipped for a missing prerequisite (make test only reports skips).
test-real-data: release
	./$(BINARY) check-data --all
	PATH="$(BUILD_PATH)" RUST_TEST_THREADS=$(TEST_THREADS) $(PYTHON) tools/test_report.py --strict -j $(JOBS)

# The tests of the Python tools (those of the body-map converter skip themselves without numpy, OpenCV, Pillow and SciPy).
test-tools:
	$(PYTHON) -m unittest discover -s tools -p 'test_*.py'

lint:
	PATH="$(BUILD_PATH)" $(CARGO) clippy --locked --all-targets -j $(JOBS)

clean:
	PATH="$(BUILD_PATH)" $(CARGO) clean

.PHONY: all build release static debug run selftest data ensure-data bodies convert check-data data-validation clean-data saves clean-saves test test-real-data test-tools lint clean
