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

# Downloads the planetary data (about 72 GB, 66 GB of it what the game cannot do well without) into ./data (or $MARS_DATA) and stores every raster image as JPEG XL (lossy for the
# pictures, lossless for the measurements; the original is deleted once its set is proven to give it back), which needs the game:
# 5 m CTX tiles are fetched later, on demand, while playing. make data ARGS="--list" shows what is there and what is missing;
# ARGS="--data DIR" picks the folder; ARGS="--no-convert" keeps the rasters as they are downloaded; run it again to resume.
data: release
	$(PYTHON) tools/fetch_data.py $(ARGS)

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

.PHONY: all build release debug run selftest data bodies convert check-data test test-real-data test-tools lint clean
