# Mars Rover Operator

An offline game in which you are the operator of a nuclear-powered rover on Mars, sitting on Earth.
Everything you see and do is delayed by the speed of light, real planetary geometry decides when you
can talk to the rover at all, and the pictures are a noisy, old-TV view of what the rover's cameras saw
one light time ago. Real Mars data is used wherever it exists (elevation, colour, infrared, 5 m imagery,
the planets' real positions, the stars, the machines that landed there); where there is no data the game
interpolates and invents plausible detail.

Written in Rust. The 3D view is a software renderer; SDL2 only opens the 800x600 window and the picture is
shown through one fixed-function OpenGL textured quad (no shaders, OpenGL 1.x/2.1 compatibility; a plain
software window is the fallback).

## What you get

* **Start anywhere, any time.** Longitude and latitude as degrees, minutes, seconds (`137°26'30"E`,
  `4°35'22"S`) or decimals, or `random`; a date `YYYY-MM-DD HH:MI:SS` between 1970-01-01 and today, or
  `random`, or `best` (a moment with a working radio link and an afternoon sun). Places such as Gale,
  Jezero, Gusev, Olympus Mons and Valles Marineris are one key press away.
* **360 degree cameras that never stop.** Visible, low light (night), near infrared, thermal infrared,
  ultraviolet, radar and lidar. Pick the camera, turn it (azimuth, elevation) and zoom in real time.
* **A real sky.** Butterscotch daylight, the blue sunset aureole, twilight, dust storms, clouds (aphelion belt
  cirrus, volcano clouds, polar hood, fog, noctilucent clouds), Phobos, Deimos, planets, Earth and, at night, the stars
  and the Milky Way (329 570 stars of the AT-HYG catalogue). The night view needs a night: look at the sun
  elevation in the corner of the picture.
* **Sensors and charts.** Pressure, air and ground temperature, wind speed and direction, gas composition,
  dust opacity, UV, cosmic radiation, light level (lux and LV), humidity, longitude, latitude, altitude, slope,
  pitch, roll, power, RTG level, light time, distance to Earth and Sun, Mars date (month, sol, time zone), sols
  since the start. Every reading has a line chart (one sample every 10 s, 2 h of pre-history, scrollable).
* **Commands with real delays.** Up to 10 waypoints per command (a leg is at most 2000 km), SEND, STOP, a speed limit and CANCEL. A
  command flies at the speed of light (up to about 22 minutes one way), waits at the rover while there is no
  link and runs in order; you see its state (in flight, received, executing, completed, aborted, cancelled) as
  the news comes back.
* **Maps.** 2D maps (colour, infrared by day, infrared by night, elevation, slope) from the whole planet to a few
  hundred metres, the driven path, planned and sent routes, slope profile along the plan, click to add a waypoint.
* **A machine that can fail.** Maximum 25 km/h on a 52 kW RTG supply, speed limited by terrain, slope, loose
  sand and rock fields; it aborts steep climbs (recoverable), tries to avoid cliffs, and rarely falls (game over).
  The RTG fades with the half-life of plutonium-238.
* **Blackouts.** When neither Earth nor the single relay orbiter (low Mars orbit, equatorial) is visible,
  or the Sun is in the way, the screen says BLACKOUT for up to a minute and time skips to the moment the link
  returns. Camera pictures of that time are lost; sensor readings and the path are sent when the link is back. No rewind.
* **Human machines.** Landers, rovers, wrecks and entry hardware appear from their landing date (Viking 1976, Pathfinder
  and Sojourner, Spirit, Opportunity, Phoenix, Curiosity, InSight, Zhurong, Perseverance, Ingenuity ...), the rovers
  drive along their real traverses. Find them on the OBJECTS page, on the map and in the camera.
* **Randomness 0..2.** 1 is the default, 0 is fully deterministic (the same game every time), 2 is the most random;
  any value in between works (`--random-level 0.755`). Weather, storms, terrain detail and hazards follow it.
* **Units.** Metric with the best fitting prefix by default (a dose rate of 5e-8 Sv/h reads `50.0 nSv/h`), switch
  to imperial or plain SI, or change every single unit on the SETTINGS page.
* **Old-TV look and Mars sound.** Snow, torn lines, dropouts, hum bars and colour bleed grow as the radio link
  gets worse; wind and dust are heard through the rover's microphone.
* **Save and load at any time**: 20 slots plus an autosave (every 5 minutes of play and on exit).

## Requirements

* Rust (edition 2021, stable) and SDL2 (found through `pkg-config`; FreeBSD, Linux and macOS are supported).
* The libjxl command line tools `cjxl` and `djxl` (packages `libjxl-tools`, `libjxl`, `jpeg-xl`): they turn the
  5 m CTX imagery into small lossy JPEG XL files and read them back. Without them the game still works with the
  coarser 232 m colour map.
* `python3` (3.7 or newer) and `curl` to download the data, and room for it: about 63 GB, plus about 250 MB for every 5 m
  tile you play on (see Data below).

## Build and run

```bash
make data       # first time only: download the planetary data (about 63 GB) into ./data, see Data below
make            # tests, then the release build
make run        # play: target/release/marsrover play
make run ARGS="--new --lon 137.4417 --lat -4.5895 --date best --random-level 0.755"
make selftest   # walk through the menus, console pages, camera modes, map layers and a blackout without a window; check and time them, pictures in shots/selftest
make lint       # cargo clippy --all-targets
```

`marsrover help` lists everything. The most useful options:

| Option | Meaning |
|---|---|
| `--random-level X` | randomness of new games, 0 (deterministic) .. 2, default 1 |
| `--seed N` | the same number repeats a random game |
| `--lon L --lat L` | start place, e.g. `137.4417`, `137d26m30sE`, `-4.5895`, `4d35m22sS` or `random` |
| `--date D` | start moment in UTC, `random` or `best` |
| `--new` | skip the menu and start with these values |
| `--fullscreen`, `--software` | full screen; no OpenGL, copy the picture to the window |
| `--frames N --screenshot F.png` | leave after N frames and save the last picture |
| `--data DIR`, `--saves DIR` | data and save folders (`$MARS_DATA`, `$MARS_SAVES`; default `./data` and `./saves`); `--data` also goes with `prepare-sky`, `prepare-overview`, `ctx-fetch` and `ctx-import` |

Environment: `MARS_DATA` and `MARS_SAVES` (folders), `MARS_OFFLINE=1` (never download a CTX tile; the 232 m maps are used
where a tile is missing), `MARS_SHOTS` (where F12 saves pictures), `MARS_TRACE=1` (timings of loading and tile decoding), `MARS_JXL_DISTANCE` (JPEG XL quality of newly converted tiles, default 1.5; lower is better and bigger).

Without a window, `marsrover screenshot --out F.png --page 3 --map-zoom 3 --lon 137.4417 --lat=-4.5895 --advance 70`
renders one console page (`--screen menu|setup|help`, `--overlay pause|help|saves`, `--mode 1..7`, `--az --el --fov`,
`--map-layer`, `--chart`); `marsrover selftest` walks through the menus, the eight console pages, every camera mode and map
layer, the pause and save screens and a blackout.

## Controls

| Where | Keys |
|---|---|
| everywhere | F1 camera, F2 sensors, F3 map, F4 charts, F5 commands, F6 system, F7 objects, F8 settings; Esc menu; P pause; F9 quick save; F10 help; F11 full screen; F12 screenshot (`shots/`) |
| camera | arrows turn (Shift faster), + / - or wheel zoom, drag with the mouse, Tab or 1..7 pick the camera, H home, N north, B back, W add a waypoint ahead, D distance ahead, Enter send, S stop |
| map | click adds a waypoint, drag pans, wheel zooms, right click removes, 1..5 layers, G global, C follow the rover, Backspace undo, Delete clear |
| commands | Enter send the plan, V send a speed limit, [ and ] change it, S stop, X cancel the selected command |
| sensors | Up/Down pick a reading, U change its unit, S metric/imperial/SI, C coordinate style |
| charts | Up/Down pick a channel, 1..7 window (or + / -), Left/Right scroll (Shift faster), Home oldest, End live, U change the unit |
| objects | Up/Down, G drive next to it, M show on the map, C look at it |

## Data

Everything the game needs is read from `./data` (or the folder of `$MARS_DATA` / `--data DIR`), so it plays fully offline
once the data is there. **The repository holds only code, documentation and tools (about 450 KB): `data/` is listed in
`.gitignore` together with `target/`, `saves/` and `shots/`, so none of the downloaded files is ever part of the git
history.** A fresh clone has no data (the game says so and points to `make data`); one command fetches it:

```bash
git clone <this repository> mars && cd mars
make data       # about 63 GB; resumable: run it again after an interruption
make run
```

`make data` runs `tools/fetch_data.py`. It knows where every file comes from (the table below), puts it into the right
subfolder of the data folder (`spice/`, `sky/`, `dem/`, `imagery/`, `objects/`), fetches the big files in several parallel
ranges (the USGS host gives about 1 MB/s per connection; the 63 GB took a little over 3 hours on the machine this was
written on), skips what is already complete (its size equals the size the server reports), resumes what is partial, and records the
time, size, SHA-256 and URL of every file in `data/MANIFEST.tsv`. Options go through `ARGS`:

| Command | Does |
|---|---|
| `make data ARGS="--list"` | shows every file, its source and whether it is already there; downloads nothing |
| `make data ARGS="--data /big/disk/mars-data"` or `MARS_DATA=/big/disk/mars-data make data` | puts the data in another folder (play with `--data DIR` or `MARS_DATA` set the same way) |
| `make data ARGS="dem sky"` | only the files whose path contains one of these words |
| `make data ARGS="--conns 4"` | connections per big file (default 12) |

The game makes the rest of `data/` itself: `ctx/` (the 5 m tiles as lossy JPEG XL, fetched on demand, see below),
`overview/` (the global map cache), `_work/` (scratch files of downloads and conversions) and the star caches in `sky/`.

The core set that `make data` downloads, about 63 GB:

| Data | Size | Use | Source and credit |
|---|---|---|---|
| HRSC+MOLA blended elevation, 200 m | 11.4 GB | 3D terrain, slopes, elevation maps | USGS Astrogeology Science Center; NASA MOLA, ESA/DLR/FU Berlin HRSC |
| Viking MDIM 2.1 colour mosaic, 232 m | 12.7 GB | colour of the ground | USGS Astrogeology Science Center, NASA/JPL |
| THEMIS infrared day and night, 100 m | 22.8 GB + 15.2 GB | infrared and thermal inertia | Arizona State University THEMIS team, USGS, NASA |
| NAIF SPICE: `de440s`, `mar099s`, leap seconds, constants | 0.1 GB | positions of the planets, Phobos and Deimos, Earth | NASA/JPL NAIF |
| AT-HYG v4.0 star catalogue | 0.2 GB | stars | astronexus/athyg (CC BY-SA 4.0), from Hipparcos, Yale BSC, Gliese |
| Milky Way 2020, 16k | 0.4 GB | the Milky Way | NASA Scientific Visualization Studio, Gaia (ESA/DPAC), Hipparcos/Tycho |
| Human hardware on Mars and the real rover traverses | 4 MB | objects | azmth.space (CC BY 4.0), from NASA/JPL, HiRISE, NSSDCA, ESA, CNSA |
| Global CTX mosaic V01, 5 m | on demand | detail from orbit | Caltech Murray Lab; images by MRO CTX, Malin Space Science Systems, NASA/JPL; Earth and Space Science, doi:10.1029/2024EA003555 |

The THEMIS night mosaic only reaches 60 degrees of latitude: further out the night infrared map shows no data and the
ground gets no thermal correction from it.

**5 m CTX imagery is downloaded on demand.** The whole mosaic is 5.7 terapixels (several terabytes), so the game
fetches one 4 x 4 degree tile when you start in it or drive close to it. The start screen says whether the tile
is on this computer; if not, a screen says "downloading data..." (about 1.8 GB, 4 to 30 minutes), the zip
is converted to lossy JPEG XL (about 250 MB, one to two minutes), the original is deleted and the tile stays for
every later game. A tile is prepared by one program at a time (an operating-system lock on a file in `data/_work`,
which a program that dies gives up by itself and which a download left running keeps until it has stopped), a damaged
download is thrown away and fetched again, and a tile that arrives while you drive, even one that another program
imported, is worked into the ground you see. Closing the game stops a download or conversion that is running (the
partial download is kept and resumed later) and the next start removes the scratch files a killed program left. If the
download is impossible the game starts with the 232 m colour map. To fetch tiles
ahead of time: `marsrover ctx-fetch presets` (the tiles of all preset places) or `marsrover ctx-fetch E136_N-08 ...`;
tiles downloaded by hand are imported with `marsrover ctx-import ZIP...`.

Below the resolution of the maps (a few metres) the terrain is invented: rocks, sand ripples, pebbles and small craters
follow the surface class and the randomness level, and are the same everywhere you look at the same place.

The first start builds a global map cache (`data/overview/overview_v1.bin`, 29 MB, about 95 s) in the background;
the star cache is built the same way (`marsrover prepare-sky`).

## How it works

* The simulation clock is the rover's clock and runs at one second per second. The operator's Earth clock is
  ahead by the one-way light time, taken from the JPL ephemeris (DE440 for the planets, Mars satellite kernel for the moons;
  that kernel covers 1995 to 2050, outside it Phobos and Deimos follow circular orbits).
  What you see is the rover state one light time old; a command sent now reaches the rover one light time later,
  while the link allows it.
* Links: direct to Earth when Earth is above the (terrain) horizon and not too close to the Sun, otherwise through the
  one relay orbiter when it sees both the rover and Earth; otherwise a blackout. Link quality drives the TV noise.
* Terrain: a clipmap of 13 levels (12.5 cm to 512 m cells) around the rover, real heights where they exist, procedural
  detail below. The camera picture is rendered by a column march into a cylindrical G-buffer (depth, albedo, light) from which all seven
  camera modes are cheap post-processes. The sky is computed per pixel.
* Environment: pressure from altitude and season, a 1-D soil heat model for ground and air temperature, dust opacity with
  seasonal storms, wind, cosmic radiation and rare solar particle events, composition, light level, clouds.
* RTG: plutonium-238 has a half-life of 87.7 years (the commonly quoted "about 82" is a rounder figure from the
  older literature); the level starts at 100 % and is shown with seven decimals.
* Saves are folders `saves/slotN/` (`meta.txt` is readable, `state.bin` is checksummed, `save.lock` keeps two running programs from writing one slot at the same time); `saves/prefs.txt` keeps units and picture settings.

## Source layout

| Module | Contents |
|---|---|
| `app`, `runner`, `cli`, `screens`, `ui`, `gfx`, `gl`, `audio` | the program without SDL, the SDL window and loop, command line, menu/setup/help/saves screens, widgets, software canvas, OpenGL presentation, procedural sound |
| `game`, `pages`, `panels`, `charts`, `mappage`, `mapview`, `prefs`, `units` | the console pages, charts, maps, settings and display units |
| `sim`, `rover`, `comms`, `telemetry`, `save`, `chaos`, `setup`, `session` | simulation, machine, radio links, sensor channels, saved games, randomness level, start form, loading job |
| `astro`, `spk`, `clock`, `env`, `world`, `sky`, `stars`, `objects` | ephemeris and geometry, environment model, sky, stars, human objects |
| `render`, `terrain`, `ground`, `region`, `rayobj`, `fx`, `dev` | 3D renderer, terrain clipmap, ground model, map windows, object ray casting, TV effect, development pictures |
| `geo`, `tiff`, `ctx`, `jxl`, `overview` | reading the big GeoTIFFs, the on-demand CTX store, JPEG XL tools, global map cache |

`cargo test` runs about 260 unit and integration tests (tests that need the downloaded data skip themselves when it is missing);
`make selftest` drives the real data through the screens listed above (not the loading and rover-lost screens).

## Licences

The code is the project's own. The fonts are the public-domain X11 misc-fixed bitmap fonts (`tools/gen_font.py`).
Data licences are those of the sources above; the AT-HYG catalogue is CC BY-SA 4.0 and the azmth.space data CC BY 4.0,
so credit "azmth.space" and the cited agencies when you share pictures made with them.
