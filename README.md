# Mars Rover Operator

An offline game in which you are the operator of a nuclear-powered rover on Mars, sitting on Earth.
Everything you see and do is delayed by the speed of light, real planetary geometry decides when you
can talk to the rover at all, and the pictures are a noisy, old-TV view of what the rover's cameras saw
one light time ago. Real Mars data is used wherever it exists (elevation, colour, infrared, 5 m imagery,
the planets' real positions, the stars, the machines that landed there); where there is no data the game
interpolates and invents plausible detail.

Written in Rust. The 3D view is a software renderer; SDL2 only opens the window (an 800x600 canvas, shown in a window from
400x300 to 1024x768 or in full screen) and the picture is shown through one fixed-function OpenGL textured quad (no shaders,
OpenGL 1.x/2.1 compatibility; a plain software window is the fallback).

## What you get

* **Start anywhere, any time.** Longitude and latitude as degrees, minutes, seconds (`137°26'30"E`,
  `4°35'22"S`) or decimals, or `random`; a date `YYYY-MM-DD HH:MI:SS` between 1970-01-01 and today, or
  `random`, or `best` (a moment with a working radio link and an afternoon sun). Places such as Gale,
  Jezero, Gusev, Olympus Mons and Valles Marineris are one key press away.
* **360 degree cameras that never stop.** Eleven pictures: visible, low light (night), near infrared, thermal infrared,
  ultraviolet, radar and lidar, and four more. **Multispectrum** is a false-colour composite (red = near infrared, green =
  visible, blue = ultraviolet); **thermal triple** is another (red = the thermal camera of the rover, green = the daytime and
  blue = the night-time infrared mosaic of the orbiter THEMIS); **3D elevation** and **3D slope** paint the ground in the colours
  of the elevation and slope maps (lit from the north-west like them), so that the relief can be read in the camera view itself.
  Pick one with Tab or the keys 1 to 9 and 0 (0 goes from the 3D elevation to the 3D slope), turn the camera (azimuth, elevation)
  and zoom in real time, from a 0.01 degree telescope (a 5 m CTX pixel is many screen pixels at 20 km) to a 180 degree fish-eye that
  shows the sky from horizon to horizon: up to 110 degrees the picture is rectilinear like any camera, beyond that a lens bends the
  outer part so that the edge is stretched no more than it is at 110 degrees (the compass tape on top follows the lens). Under
  the picture the readout gives the direction and field of view, the rover's heading, pitch, roll, speed and altitude, and the light in lux and as LV (the
  photographer's light value at ISO 100: 15 is full sun on Earth, a Martian noon is about 13 to 14).
* **A real sky.** Butterscotch daylight, the blue sunset aureole, twilight, dust storms that dim and tint the view,
  clouds (aphelion belt cirrus, volcano clouds, polar hood, fog, noctilucent clouds), Phobos, Deimos, the planets, Earth and its
  Moon, our two relay orbiters and, at night, the stars and the Milky Way (329 570 stars of the AT-HYG catalogue). The cameras
  are 360 degree and look up to the zenith (U): by day there are no stars, at dusk the first ones and the planets come out,
  a sunrise or sunset is a matter of waiting for it. K points the camera at the next body (the Sun, Phobos, Deimos, Earth, Jupiter ...
  whatever is above the horizon, Shift+K the previous one) and L puts names and magnitudes on them. A relay orbiter is a
  lit sphere: you see it as a moving star-like point only while it is above the horizon and the sky is dark enough. The
  equatorial one (400 km up) shows for at most about 19 minutes of every 129, and not at all beyond about 26 degrees of
  latitude; the polar one (see Two relay orbiters) is a slow point in the sky of the high latitudes for a good part of its 18.5 hour orbit. The night
  view needs a night: look at the sun elevation in the corner of the picture.
* **Sensors and charts.** Pressure, air and ground temperature, wind speed and direction, gas composition,
  dust opacity, UV, cosmic radiation, light level (lux and LV), humidity, longitude, latitude, altitude, slope,
  pitch, roll, power, RTG level, light time, distance to Earth and Sun, Mars date (month, sol, time zone), sols
  since the start. Every reading has a line chart (one sample every 10 s, 2 h of pre-history, scrollable). **Log scale:** `L`
  (or the L LOG button) turns a chart into a logarithmic one, for every reading that is never negative: the light level, which
  falls from tens of thousands of lux at noon to 0.0003 lx under the stars, is a flat line near zero on a linear chart and a smooth
  S on a log one. A line at every power of ten (1, 2, 5 between them over a few decades, every digit over less than two), a
  zero reading is drawn on a bottom line marked 0, and the unit keeps the smallest reading readable (0.0003 lx, not 3e-7 klx).
  Temperatures, the altitude, the coordinates, the angles (wind direction, pitch, roll, sun elevation) and the LV, which is a
  logarithm already, say `L n/a`. Each chart has its own scale, remembered in `saves/prefs.txt` (`chartlog`).
* **Commands with real delays.** Up to 10 waypoints per command (a leg is at most 2000 km), SEND, STOP, a speed limit, CANCEL, the
  reductor (T) and the panic key RECOVER (R), both described below. A
  command flies at the speed of light (up to about 22 minutes one way), waits at the rover while there is no
  link and runs in order; you see its state (in flight, received, executing, completed, aborted, cancelled) as
  the news comes back. The COMMANDS SENT table counts every command down twice: AT ROVER is when it gets to the rover, and
  BACK TO OP is when the first news of it is back with the operator, so you know when its effect will be live on your screens.
* **Maps.** 2D maps (colour, infrared by day, infrared by night, elevation, slope) from the whole planet down to 30 m across,
  the driven path, planned and sent routes, slope profile along the plan, click to add a waypoint.
* **A machine that can fail.** Maximum 25 km/h on a 52 kW RTG supply, speed limited by terrain, slope, loose
  sand and rock fields; it aborts steep climbs (recoverable), tries to avoid cliffs, and rarely falls (game over).
  The RTG fades with the half-life of plutonium-238.
* **The poles.** Latitude goes all the way to 90 degrees: `--lat 90` and `--lat -90` are the poles themselves, and you can drive
  across them (the way on leads along the opposite meridian). The terrain around a pole is conditioned: the elevation there is a
  function of longitude only, so it is tapered to a smooth plain within ten kilometres, and the colour and the infrared maps (which
  stop a degree or two short of a pole) are filled in from the ring around it. The local map is a plane tangent at the start, and
  its north (the camera's, the F3 map's and the waypoints') is the grid north, which turns against the meridians the farther you go
  from the start and the closer you are to a pole: every bearing that the game shows, and every sky position, is the true one (at
  the north pole every direction is south, and the grid north there is the meridian of longitude start + 180). Above 75 degrees the F3
  map becomes a polar one (north up, the pole in the middle of the map, latitude circles and meridian rays, the heading arrow and the
  distance from the rover on the true bearing) and goes back to the plain map below 70 degrees. Earth is never more than 25 degrees
  above or below the equator of Mars, so at a pole the direct link works only while the declination of Earth has the sign of that
  pole, with Earth low in the sky (the horizon of the terrain matters), and the polar relay orbiter is what keeps the link otherwise;
  `--date best` therefore looks back for a whole Mars year for a moment with the Sun and a link. A pole has a polar night of half the
  year (the Sun is below the horizon from Ls 180 to 360 at the north pole and from 0 to 180 at the south pole; at 85 degrees from about 190 to 350
  in the north): the sky is dark, with stars and moons, and the low light and thermal cameras are the ones to use.
* **Polar caps, thin air and deep basins.** Poleward of about 35 degrees the ground cools below the frost point of carbon dioxide
  (about 148 K at the Martian pressure) in the autumn, and a slab of dry ice freezes out; it holds the ground at the frost point (about
  -124 C) until the Sun has turned all of it back to gas. The game runs a slow soil model through a Mars year for the place and the ground
  you stand on (its albedo and thermal inertia), so the slab has a mass (kg/m2), a thickness (about a third of a metre at 85 N in the early
  spring, two thirds of a metre at 85 S in the southern winter) and a share of the ground that it covers: the camera paints the ground
  whitish with it (first lost where the Sun faces the ground, on rock and on the darkest ground, last on flat, shaded, fine ground). The
  northern slab is gone by about Ls 90 and comes back from Ls 180; the southern cap never goes away near the pole (a residual slab all
  year) and is the heavier one. A sunlit slab sublimates: the gas pushes the air outwards, a **thaw wind** of up to about 36 m/s,
  the pressure and the dust opacity at the rover change with it, and now and then a **gas jet** of gas and dust bursts through
  the ice somewhere within about 800 m (they come in five-minute slots, as often as the sun on the ice is strong, and the same ones every time at randomness 0).
  A jet that breaks out within 400 m is reported in the log; within 150 m its blast hurts the rover (up to 30 per cent of its health for a strong jet at
  its mouth, falling with the square of the distance), stops the drive and drops the queue (safe mode), and a strong
  jet right under the wheels (within 30 m) bursts the ground and ends the game. The slab also changes the driving: ice on the ground takes up to
  4 degrees off the climb ability (never below the 4 of the hardest game), and the crust of a slab that is thawing breaks under the wheels
  in weak spots, a fixed pattern of the ground (about one in 2.5 km where the slab is complete and the thaw is at its fastest, rarer
  with less ice and less sun, more often in a world with more randomness): the drive aborts with `ICE CRUST GAVE WAY`, the rover
  loses 3 per cent of its health, and the next try goes through the spot. At the other end, the top of Olympus Mons (21 km) has
  about 90 Pa of air and a density of 0.002 kg/m3 (a basin such as Hellas, 7 km below the datum, more than 1000 Pa), and the SENSORS page (F2,
  KEYS AND ALERTS) says in one line what water would do on the ground there: `ICE`, `VAPOUR ONLY`
  (below the triple point of 612 Pa a liquid cannot stay: the summits and every high place), `LIQUID POSSIBLE` (between the triple point and the
  boiling point at that pressure, which is a few degrees above freezing in the deepest basins: dark, dusty ground of a basin on a
  southern summer afternoon) and `BOILS`. The same panel shows the CO2 slab (`CO2 ICE: slab 37 cm, covers 100 %, freezing out 0.02 mm/h`), the thaw wind and a jet (`THAW WIND 12 m/s   GAS JET 215 m away`).
* **How steep it climbs (max slope, 4 to 60 degrees).** The steepest slope the rover climbs on loose sand is 14 degrees by default;
  choose 4 (a hard game) to 60 (an extreme climber) with `--max-slope`, the Max slope field of the New game form (type it, or F9 / F10
  and the buttons step it by a tenth of a degree, Shift by a degree, Ctrl by a hundredth) or the preferences. Other ground follows: regolith holds 10 degrees more, rock 14, ice 2
  less, and the limits for climbing across a slope, going down and tipping over move with it. Near its limit the rover slows
  down to a crawl (at least 0.12 m/s) but keeps going; above it the wheels slip and the drive aborts after a while with
  `WHEELS SLIPPING ON 20° SLOPE (loose sand LIMIT 14°) - TRY ANOTHER WAY`. A slope itself is never counted as an obstacle: only a ledge on it
  is. The max slope is chosen once for a game and saved with it (older saves have 14); it changes while playing only in the
  `--allow-params-edit` mode (the SETTINGS row is `(locked)` otherwise).
* **The reductor (T).** The low range of an all-terrain vehicle: 10 degrees more climb, but at most 5 km/h (5 times less) and only
  one waypoint, at most 1 km from the rover (the planner replaces the waypoint instead of adding one, and refuses a farther one).
  T sends `REDUCTOR ON`, and with exactly one waypoint planned also the drive behind it; T again sends `REDUCTOR OFF` and normal driving is back.
  The gear command waits in the queue like a drive, so the rover never changes gear while it is moving.
* **Recover (R), the panic key.** After a slope has stopped the rover a red `R RECOVER` button shows on every page; the key works at any
  time. The command stops the rover and drops what it was doing and what was queued, then the rover looks at the ground around it
  (at most 1 km) and picks the cheapest way to firm ground: at least 25 m away, gentle enough for its climbing ability, with
  no ledge, using the reductor when it has to. It decides the speed (0.3 to 3 m/s, at most 1.2 m/s in the low range) and drives
  that one waypoint. When the ground around it is too steep in every direction it says `NO WAY OUT` and waits. The way it chose
  is on the map and in the camera once Earth has heard that the rover took it.
* **Blackouts.** When neither Earth nor either of the two relay orbiters is visible,
  or the Sun is in the way, the screen says BLACKOUT for up to a minute and time skips to the moment the link
  returns. Camera pictures of that time are lost; sensor readings and the path are sent when the link is back. No rewind.
* **Two relay orbiters.** The first circles Mars 400 km over the equator and never serves the polar regions, where Earth is often
  below the horizon as well. The second flies a long Molniya-type ellipse: a period of three quarters of a sol (18.5 hours, four
  orbits in three sols), eccentricity 0.6, 3356 km above the ground at the closest point and 23591 km at the farthest,
  inclination 63.4 degrees (the critical one, so that the orbit does not turn) and its major axis in the plane of the equator: it
  climbs to 63 degrees of latitude in both hemispheres in every orbit, its four far points over the equator are 90 degrees of
  longitude apart, and no place is left without it. It gives the high latitudes a link when neither Earth nor the first
  relay is in view (the direct link is used first, then the first relay, then this one). It has less powerful equipment: its link is
  weaker (it shows magenta `VIA POLAR` in the top bar) and it adds 3 seconds of delay for switching between the satellites and
  processing the data, which builds up slowly when the link changes to it, so that the view of the rover only runs slower for a moment and never jumps.
  Radio level 0 is an ideal link: the quality is 100 % whenever there is a link at all, by this relay too (the delay is still there), and a
  blackout is still a blackout.
* **Human machines.** Landers, rovers, wrecks and entry hardware appear from their landing date (Viking 1976, Pathfinder
  and Sojourner, Spirit, Opportunity, Phoenix, Curiosity, InSight, Zhurong, Perseverance, Ingenuity ...), the rovers
  drive along their real traverses. Find them on the OBJECTS page, on the map and in the camera.
* **Randomness 0..2.** 1 is the default, 0 is fully deterministic (the same game every time), 2 is the most random;
  any value in between works (`--random-level 0.755`, or typed into the New game form). Weather, storms, terrain detail and
  hazards follow it. The level belongs to the game and is saved with it.
* **Radio level 0..2.** How much the radio link spoils the picture. 1 (the default) is the game as it was made: the
  picture is as good as the link of the moment, with a slow drift. 0 is an ideal link at every moment (no snow, no torn
  lines, the best that the data can show, for example the faintest stars). 2 is a rescue mode: every link is almost gone,
  the quality keeps swinging between snow and a glimpse of a picture, with fades and held frames (a weak-signal warning is
  written on the picture). Any value in between works (`--radio-level 1.5`); the swings grow with the randomness level.
  It is a parameter of the game like the randomness and the max slope: the New game form has a **Radio level** field next to
  them (type it, or F1 / F12 and the buttons step it by a hundredth, Shift by a tenth, Ctrl by a thousandth), the loading
  screen, the menu and the SYSTEM page show it, a saved game keeps its own (saves of an older version leave the level of the
  run as it is), and the form starts with the last level used. The **Old-TV picture effect** of the SETTINGS page is a different
  thing, a taste of your own about how much of the link's snow and torn lines is drawn (off hides them); it can be changed in
  any game, while the radio level can be changed in a game only in the editing mode below.
* **Editing the three parameters while playing.** Off by default: the SETTINGS page shows the Random level, the Radio level and the
  Max slope rows as `(locked)`. Start with `--allow-params-edit` to change them live (Left/Right step the levels by 0.01 and the
  slope by 0.1 degree, Shift by ten times and Ctrl by a tenth of that, or type the value: Enter, E or the TYPE button; a click
  jumps through 0, 0.5, 1, 1.5, 2 and through 4, 8, 14, 20, 30, 45, 60 degrees, a right click
  steps back): a new random level builds the terrain again, with the seed of the game, a new max slope is felt by the rover at once and
  saved with the game; the switch cannot be turned on or off inside a game, and nothing else is locked. Without it the three
  are chosen once, at the start (the New game form).
* **Units.** Metric with the best fitting prefix by default (a dose rate of 5e-8 Sv/h reads `50.0 nSv/h`), switch
  to imperial or plain SI, or change every single unit on the SETTINGS page.
* **Old-TV look and Mars sound.** Snow, torn lines, dropouts, hum bars and colour bleed grow as the radio link
  gets worse; wind and dust are heard through the rover's microphone. `,` makes it quieter, `.` louder (a percent a press,
  Shift: 5 %, Ctrl: a tenth of a percent), `/` mutes, and the buttons next to MENU and PAUSE at the top do the same; `--no-sound` never opens the sound system.
* **Save and load at any time**: 20 slots plus an autosave (every 5 minutes of play and on exit); F9 saves at once, Esc then S / L
  opens the save and load lists, and the SETTINGS page (F8) has Save game and Load game rows (see Saving and loading).
* **Fine steps and typed values everywhere.** Every key or click that changes a number makes a small step; Shift makes a big step
  (five to ten times more) and Ctrl a tiny one (a fifth to a tenth): the camera turn and zoom (the field of view goes down to 0.01
  degrees), the map scale and its panning, the chart window and its scrolling, the speed limit, the volume, the levels and the max slope.
  The wheel works the same way. Wherever a number is set, E (or the TYPE button, or Enter on a settings row) opens a dialog in which the
  value is typed: the camera aim (azimuth, elevation, field of view), the map scale, the chart window, the speed limit of a command,
  the volume, and, where editing is allowed, the random level, the radio level and the max slope.
* **Keyboard and mouse.** Every button on the screen is also a key (the button says which), and what used to need the
  keyboard has a button now: the top bar has MENU (Esc), PAUSE (P), the volume buttons and SHOT (F12); the camera page has
  BACK, PREV / NEXT BODY, LABELS and ZENITH; the charts page OLDEST, UNIT and LOG; the commands page REDUCTOR and RECOVER; the map page W, a waypoint at the cross in the
  middle of a map that was moved.

## Requirements

* Rust (edition 2021, stable; built and tested with 1.98.1) and SDL2 (found through `pkg-config`). **FreeBSD 15 and Linux
  (x86-64) are the platforms this is made for**: it is written, played and tested with the real data on FreeBSD; on Linux it builds,
  passes the tests and plays (an independent review did that on Debian), and `.github/workflows/ci.yml` builds, tests and lints
  it on every push without the big data. macOS has not been tried.
* The libjxl command line tools `cjxl` and `djxl` (packages `libjxl-tools`, `libjxl`, `jpeg-xl`): they turn the
  5 m CTX imagery into small lossy JPEG XL files and read them back. Without them the game still works with the
  coarser 232 m colour map.
* `python3` (3.7 or newer) and `curl` to download the data, and room for it: about 63 GB, plus about 250 MB for every 5 m
  tile you play on (see Data below).

From a bare machine to a first start:

```bash
pkg install rust sdl2 pkgconf libjxl curl python3 git                                     # FreeBSD (or Rust from rustup)
sudo apt install build-essential pkg-config libsdl2-dev libjxl-tools curl python3 git     # Debian, Ubuntu (Rust from rustup.rs)

git clone https://github.com/lukaszgryglicki/mars && cd mars
make data           # downloads the planetary data, see Data below; resumable, run it again after an interruption
make check-data     # what is on this computer, what the game does without the rest, what is still to download
make run            # builds the optimized binary, then plays
```

`make data ARGS="naif0012 pck00011 de440s mar099s dem"` (11.5 GB) fetches the least that starts the game, the planet kernels and the
elevation model; `make check-data` says what each file that is still missing would add.

## Build and run

```bash
make data       # first time only: download the planetary data (about 63 GB) into ./data, see Data below
make release    # only compile the final optimized binary: target/release/marsrover (make build is the same); then ./target/release/marsrover play
make            # tests, then the release build
make run        # build if needed, then play: target/release/marsrover play
make run ARGS="--new --lon 137.4417 --lat -4.5895 --date best --random-level 0.755"
make selftest   # walk through the menus, console pages, camera modes, map layers and a blackout without a window; check and time them, pictures in shots/selftest
make lint       # cargo clippy --all-targets
make check-data # which data files and tools are on this computer, what the game does without the missing ones, what is still to download
make test       # all the tests, with a summary of how many really checked something and which were skipped for a missing prerequisite
make test-real-data   # the same on a computer that has the whole data set and the libjxl tools: fails when a test had to skip
make test-tools # the tests of the Python tools (the body-map converter's skip themselves without numpy, OpenCV, Pillow and SciPy)
```

`marsrover help` lists everything. The most useful options:

| Option | Meaning |
|---|---|
| `--random-level X` | randomness of new games, 0 (deterministic) .. 2, default 1 |
| `--radio-level X` | radio level of new games, 0 (an ideal link, no picture effects) .. 2 (a rescue mode), default 1; the New game form starts with it, and a saved game keeps its own |
| `--max-slope DEG` | the steepest slope the rover climbs on loose sand, 4 (a hard game) .. 60 (an extreme climber), default 14; chosen once for a game and saved with it |
| `--allow-params-edit` | the SETTINGS page may change the random level, the radio level and the max slope while playing; off by default, fixed for the run |
| `--seed N` | the same number repeats a random game |
| `--lon L --lat L` | start place, e.g. `137.4417`, `137d26m30sE`, `-4.5895`, `4d35m22sS` or `random` |
| `--date D` | start moment in UTC, `random` or `best` |
| `--new` | skip the menu and start with these values |
| `--fullscreen`, `--software` | full screen (F11 toggles it while playing); no OpenGL, copy the picture to the window |
| `--size WxH` | window: 400x300, 512x384, 640x480, 800x600 (the default) or 1024x768 (the largest); remembered |
| `--resolution R` | camera picture: `auto`, `low` 320x168, `medium` 480x252 or `high` 640x336 (the largest); remembered |
| `--no-sound` | silent: the sound system is never opened (no sound card needed) |
| `--frames N --screenshot F.png` | leave after N frames and save the last picture |
| `--data DIR`, `--saves DIR` | data and save folders (`$MARS_DATA`, `$MARS_SAVES`; default `./data` and `./saves`); `--data` also goes with `prepare-sky`, `prepare-overview`, `ctx-fetch`, `ctx-import` and `check-data` |

Environment: `MARS_DATA` and `MARS_SAVES` (folders), `MARS_OFFLINE=1` (never download a CTX tile; the 232 m maps are used
where a tile is missing), `MARS_SHOTS` (where F12 saves pictures), `MARS_TRACE=1` (timings of loading and tile decoding), `MARS_JXL_DISTANCE` (JPEG XL quality of newly converted tiles, default 1.5; lower is better and bigger).

Without a window, `marsrover screenshot --out F.png --page 3 --map-zoom 3 --lon 137.4417 --lat=-4.5895 --advance 70`
renders one console page (`--screen menu|setup|help`, `--overlay pause|help|saves`, `--mode 1..11`, `--az --el --fov` with `--el 90`
the zenith and `--fov` from 0.01 to 180 degrees, `--labels` to name the sky bodies, `--map-layer`, `--map-zoom 0..11` or `--map-km 0.03..4000`,
`--chart`, `--chart-window 1..7`, `--radio-level`, `--allow-params-edit`); `marsrover selftest` walks through the menus, the eight console pages, every camera mode and map
layer, the pause and save screens and a blackout.

## A first mission

Nothing waits for you and nothing is faster than light: the clock runs one second per second, and a command takes minutes to
reach the rover and its news as long to come back. A first drive, in about a quarter of an hour:

1. **Start.** `make run`, then New game: F7 / F8 pick a place (Gale is a fine first one; 44 are listed), Shift+F7 / F8 a moment of
   history (a landing day, a dust storm, a solar conjunction ...), F4 a good date (a working radio link
   and an afternoon sun), Enter starts. Or at once: `./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best`.
2. **Look** (F1). Arrows turn the camera, + / - or the wheel zoom, Tab changes the picture (visible, night, infrared ...). It is the
   rover as it was one light time ago.
3. **Plan** (F3, the map). Zoom in with the wheel to a few hundred metres across and click where the rover should drive: every click
   is a waypoint (up to ten), Backspace takes the last one back and Delete clears the plan.
4. **Send** (F5: Enter or the SEND PLAN button). The RADIO TIMING panel says when a command sent now reaches the rover and when its
   first news is back with you, and the COMMANDS SENT table counts both down for every command: **AT ROVER** is its arrival and
   **BACK TO OP** the moment its effect is first live on your screens.
5. **Wait.** The state of the command moves on as the news comes back: in flight, received, executing, completed, or aborted with its
   reason (a slope too steep, a ledge). Nothing on the screens changes before BACK TO OP; that is the game.
6. **If a slope stops the rover** a red R RECOVER button shows on every page: R sends the recover command (it travels like any other)
   and the rover finds firm ground within 1 km by itself. T is the reductor, the low range for steep ground (5 km/h, one waypoint at
   most 1 km away).
7. **Save** with F9 at any time; Esc then L loads a game again (see Saving and loading).

## Controls

| Where | Keys |
|---|---|
| everywhere | F1 camera, F2 sensors, F3 map, F4 charts, F5 commands, F6 system, F7 objects, F8 settings; Esc menu; P pause; **R recover (the panic key; in the pause menu R resumes)**; F9 quick save; F10 help; F11 full screen; F12 screenshot (`shots/`); `,` quieter, `.` louder, `/` mute; **Shift makes the step of any number a big one, Ctrl a tiny one; E types the number of the page** (camera aim, map scale, chart window, speed limit). The top bar has buttons for MENU, PAUSE, the volume and SHOT; a red R RECOVER button shows above the message line when a slope has stopped the rover |
| camera | arrows turn, + / - or wheel zoom (0.01 to 180 degrees: 3 % a press, Shift 15 %, Ctrl 0.6 %), drag with the mouse, Tab or 1..9 and 0 pick the picture (11 of them: visible, night, near infrared, thermal, ultraviolet, radar, lidar, multispectrum, thermal triple, 3D elevation, 3D slope; 0 goes from one 3D view to the other), E types the azimuth, elevation and field of view, H home, N north, B back, U look at the zenith, K / Shift+K point at the next / previous sky body (Sun, moons, planets, Earth, relay orbiters), L name the sky bodies, W add a waypoint ahead, D distance ahead, Enter send, S stop, T reductor on / off |
| map | click adds a waypoint, drag or arrows pan (a cross marks the middle of a moved map: W adds a waypoint there), wheel or + / - zoom (from the whole planet to 30 m across), E types the scale, right click removes, 1..5 layers, G global, C follow the rover, Backspace undo, Delete clear |
| commands | Enter send the plan, V send a speed limit, [ and ] change it (E types it), S stop, X cancel the selected command, T reductor on / off (with one waypoint planned it sends the drive too), R recover |
| sensors | Up/Down pick a reading, U change its unit, S metric/imperial/SI, C coordinate style |
| charts | Up/Down pick a channel, 1..7 window, + / - stretch or shrink it (E types its length), Left/Right scroll (Shift faster, Ctrl slower), Home oldest, End live, U change the unit, L log scale on / off (readings that are never negative) |
| objects | Up/Down, G drive next to it, M show on the map, C look at it |
| settings | Up/Down pick a row, Left/Right, a click or Enter change it (Shift: big steps, Ctrl: tiny ones; E or the TYPE button types a number): unit system, coordinates, old-TV effect, random level, radio level and max slope (all three locked unless the game was started with `--allow-params-edit`), scan lines, camera resolution, volume, sound, window size, full screen, Save game and Load game (Enter opens the slot list), then every display unit |
| new game | Tab / Up / Down pick a field, F2 random place, F3 random date, F4 best date, F5 / F6 randomness, **F1 / F12 radio level**, F9 / F10 max slope (Shift: big steps, Ctrl: tiny ones), F7 / F8 or PageUp / PageDown the 44 places (the wheel scrolls the list, a click picks), **Shift+F7 / F8 or Shift+PageUp / PageDown the 27 dates** (landing days with their places, dust storms, closest approaches, solar conjunctions, seasons), Enter starts |

## Saving and loading

A save holds the whole simulation: where the rover is, its heading, health, odometer and RTG level, both clocks, the commands in
flight and in the queue (the gear and recover commands included), the sensor history behind the charts, the driven track, the message log, the
max slope and the gear (the reductor) of the rover, the radio level, and the seed and randomness level
(terrain and weather are rebuilt from those). Loading brings back exactly the saved moment; nothing happens to the rover while the
game is not running. The camera direction, zoom and mode, the map view and the selections on the pages are not saved and start at their
defaults. Loading replaces the game that is running, so
save it first if you want to keep it.

| To | Do |
|---|---|
| Save at once | **F9** while playing (quick save). It writes into the slot this game was last saved to or loaded from, or, in a new game, into the first free slot of 1 to 20 (and keeps using that one), so one game never overwrites another; a "quick saved to slot N" message appears |
| Save into a slot you choose | **Esc** (the pause menu; the game pauses), then **S**. Pick a slot with Up/Down, PgUp/PgDn, Home/End or a click, and press **Enter** (button ENTER SAVE HERE); a game already in that slot is replaced. **N** saves into the first free slot, **D** twice deletes the selected slot, **Esc** goes back |
| Load | **Esc**, then **L** (in the main menu: L LOAD A SAVED GAME). The list opens on the newest save; pick a slot and press **Enter**. A "PREPARING THE ROVER" screen reads the maps, then the game goes on from the saved moment |
| Save or load from the settings | **F8**, the **Save game** and **Load game** rows: **Enter** (or a click, Space) opens the same slot list as above |
| Autosave | slot 0, shown as `autosave` in cyan: written every 5 minutes of play (not while paused, in a blackout, or after the rover is lost) and when the program ends (closing the window, or **Esc**, **Q** SAVE AND QUIT). It loads like any slot; by hand only slots 1 to 20 can be written |

A quick test: press F9, let the game run (or turn the camera, or send a command), then Esc, **L**, Enter: the clocks and the rover are back
at the moment of the save.

The saves are folders `saves/slotN/` (`meta.txt` is a readable summary, `state.bin` the checksummed state), and `saves/prefs.txt` keeps
the units, picture, sound and window settings, the log scales of the charts and the randomness, radio level and max slope that the New game form
starts with (the ones of the last game). Saves of an older version
load as they were made: a game saved before the max slope existed has the default 14 degrees and the normal gear, and one saved before the radio level was
kept (saves of version 4 and older) leaves the radio level of the run as it is. `--saves DIR` or `MARS_SAVES` choose another folder; `saves/` is not part of the git history.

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

`marsrover check-data` (or `make check-data`) says which of this is on the computer, in three groups: **required**, without which
the game cannot start (`de440s`, `mar099s` and the elevation model); **optional**, each with what the game does without it (no colour
from orbit, no infrared map, a plain night sky ...); and the **tools** `cjxl` / `djxl` and `curl`, followed by the 5 m CTX tiles that are already
here and the state of the global map cache. The last line is the state: `complete`, `the game starts` (what is missing is listed
above, with the gigabytes `make data` still has to fetch) or `the game cannot start`. The exit code is 0 when the game can start, 1 when it
cannot and 2 for an unknown option; `--all` also wants every optional file and both tools (exit 1 otherwise), the gate that `make test-real-data` begins with.
It honours `--data DIR` and `MARS_DATA` like the game. A place whose 5 m tile is not here is played with the 232 m colour map, and
with `MARS_OFFLINE=1` it is never fetched.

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
ground gets no thermal correction from it. The licence of every data set is listed under [License](#license) at the end.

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
ahead of time: `marsrover ctx-fetch presets` (the tiles of the first 14 places of the New game list, the classic ones) or `marsrover ctx-fetch E136_N-08 ...`;
tiles downloaded by hand are imported with `marsrover ctx-import ZIP...`.

Below the resolution of the maps (a few metres) the terrain is invented: rocks, sand ripples, pebbles and small craters
follow the surface class and the randomness level, and are the same everywhere you look at the same place.

The first start builds a global map cache (`data/overview/overview_v1.bin`, 29 MB, about 95 s) in the background. The cache
records the size and modification time of the four rasters it was made from (elevation, colour, infrared day and night):
when one of them is installed later (the colour and infrared mosaics after a first run with the elevation model only),
replaced or removed, the next start builds the cache again by itself, and the map page says "building the global map" while
it does. The old file stays in use until the new one is complete (a file is only ever replaced whole), and when a new one
cannot be built the old one is kept. A cache of the first version, which recorded nothing, is kept while it has the layers
there are rasters for and is newer than all of them. `marsrover prepare-overview` makes the cache now (it says when it is
current already), `marsrover prepare-overview --rebuild` makes it again even then. The star cache is built the same way
(`marsrover prepare-sky`).

## How it works

* The simulation clock is the rover's clock and runs at one second per second. The operator's Earth clock is
  ahead by the one-way light time, taken from the JPL ephemeris (DE440 for the planets, Mars satellite kernel for the moons;
  that kernel covers 1995 to 2050, outside it Phobos and Deimos follow circular orbits).
  What you see is the rover state one light time old; a command sent now reaches the rover one light time later,
  while the link allows it.
* Links, in this order: direct to Earth when Earth is above the (terrain) horizon and not too close to the Sun; otherwise through the
  equatorial relay orbiter when it sees both the rover and Earth; otherwise through the polar relay orbiter when it does; otherwise a
  blackout. The link budget (25 dB at 1 AU, the free-space loss, dust and the Sun's noise) gives each path a quality and a data rate: the
  equatorial relay about 0.6 and the polar one about 0.3 on average, against about 0.85 for the direct link in March 2021, and the polar
  relay adds 3 seconds of delay (`Sim::step` ramps it at 0.25 s per second). Link quality drives the TV noise; radio level 0 makes it 1.
* Climbing: `rover::Limits` turns the max slope S and the gear into the limits of every kind of ground (climbing S, S + 10 on regolith, S + 14
  on rock, S - 2 on ice, plus 10 in the low range; across a slope 22 + (S - 14) / 2 and so on), and the drive code and the recover planner
  use the same numbers. The slope of the ground is not an obstacle by itself: a step or a bump counts only beyond what the slope explains.
  Recover (`recover.rs`) marches 36 headings out to 1 km on the true ground with the rover's own verdicts, picks the cheapest haven (25 m away or more,
  gentle enough, no ledge, normal gear first, then the low range), and dry-runs the best six with the real drive step before it commits.
* Terrain: a clipmap of 13 levels (12.5 cm to 512 m cells) around the rover, real heights where they exist, procedural
  detail below. The camera picture is rendered by a column march into a cylindrical G-buffer (depth, albedo, light) from which all eleven
  camera modes are cheap post-processes (the 3D views read the elevation and slope of the ground at every pixel). The sky is computed per pixel.
* Lens: up to a 110 degree field of view the camera is a pinhole (`r = f tan(theta)`, straight lines stay straight). Beyond that
  it is a lens `r = (f / s) tan(s theta)` with `s = 55 degrees / (half the field of view)`: the middle keeps the scale of the
  pinhole, the picture edge is stretched no more than that of a 110 degree picture, and 180 degrees shows everything from
  horizon to horizon. The sky, the objects, the waypoint marks and the compass tape all use the same projection.
* Radio level: the camera effects (snow, torn lines, dropouts, held frames) come from the quality of the link, which is a function of the real
  link, the random level and the radio level; level 0 skips the effects altogether. It is presentation only and never touches the simulation,
  but it is a parameter of the game: the form chooses it, a saved game (version 5) keeps it, and the Old-TV setting only decides how much of the effect is drawn.
* Sky: the Sun and its aureole, Phobos and Deimos (phase, and eclipsed in Mars' shadow), the planets and the Earth and Moon
  from the ephemeris with phase-dependent magnitudes, the stars and the Milky Way, clouds, and the two relay orbiters, placed from their
  orbits as sunlit spheres (the equatorial one, 400 km up, is in Mars' shadow for about a third of every orbit and never above the horizon
  beyond about 26 degrees of latitude; the polar one is a two-body ellipse at the critical inclination), drawn only against a dark sky. The camera exposure looks at the sky as well as the ground, so a sunset or a
  dust storm is dim instead of blown out.
* Environment: pressure from altitude and season, a 1-D soil heat model for ground and air temperature, dust opacity with
  seasonal storms, wind, cosmic radiation and rare solar particle events, composition, light level, clouds.
* RTG: plutonium-238 has a half-life of 87.7 years (the commonly quoted "about 82" is a rounder figure from the
  older literature); the level starts at 100 % and is shown with seven decimals.
* Saves are folders `saves/slotN/` (`meta.txt` is readable, `state.bin` is checksummed, `save.lock` keeps two running programs from writing one slot at the same time); `saves/prefs.txt` keeps units, picture settings, chart scales and the randomness, radio level and climb ability that the New game form starts with.

## Source layout

| Module | Contents |
|---|---|
| `app`, `runner`, `cli`, `screens`, `ui`, `gfx`, `gl`, `audio` | the program without SDL, the SDL window and loop, command line, menu/setup/help/saves screens, widgets, software canvas, OpenGL presentation, procedural sound |
| `game`, `pages`, `panels`, `charts`, `mappage`, `mapview`, `prefs`, `units` | the console pages, charts (linear and log axes), maps, settings and display units |
| `sim`, `rover`, `recover`, `comms`, `telemetry`, `save`, `chaos`, `radio`, `setup`, `session` | simulation, machine (climb limits, the reductor gear), the recover planner, radio links (three paths), sensor channels, saved games, randomness level, radio level, start form, loading job |
| `astro`, `spk`, `clock`, `env`, `world`, `sky`, `stars`, `objects` | ephemeris and geometry, environment model, sky, stars, human objects |
| `render`, `terrain`, `ground`, `region`, `rayobj`, `fx`, `dev` | 3D renderer, terrain clipmap, ground model, map windows, object ray casting, TV effect, development pictures |
| `geo`, `tiff`, `ctx`, `jxl`, `overview` | reading the big GeoTIFFs, the on-demand CTX store, JPEG XL tools, global map cache |

`make test` runs the unit and integration tests through `tools/test_report.py`, which ends with a summary: how many passed, failed,
were ignored or filtered out, how many of the passes really checked something, and how many skipped themselves (a `SKIP` line) because a
prerequisite is missing (the data, `cjxl` / `djxl`, `curl`), counted by reason. Plain `cargo test` hides that, a test that skips still
passes. A computer without the 63 GB, and the CI workflow, run everything that needs no data; `make test-real-data` is the gate for a
computer that has everything (`check-data --all`, then the same run with `--strict`, which fails when any test had to skip).
`make selftest` drives the real data through the screens listed above (not the loading and rover-lost screens).

## License

This application's source (`src/`, `tests/`, `tools/`, the `Makefile` and the documentation) is licensed under
[AGPL-3.0-only](LICENSE), the same licence as the author's `dng-monochrome`; `Cargo.toml` says the same. The source files carry no
per-file headers. Dependencies retain their respective licences, and the application's AGPL licence does not relicense
them: the Rust crates in `Cargo.lock` that `cargo metadata` shows for a normal build are all permissive (MIT, Apache-2.0,
BSD-2-Clause, BSD-3-Clause, Zlib, 0BSD, Unlicense, Unicode-3.0; none is copyleft), SDL2 is zlib-licensed, and `cjxl` / `djxl` (libjxl,
BSD-3-Clause) and `curl` are only run as separate programs. Distributing a built binary means observing those notices.

**The data is not part of this repository and is not covered by the AGPL.** It is downloaded from the original publishers
(`make data`, and the CTX tiles on demand), keeps their terms, and neither relicenses the code nor is relicensed by it.
The terms below were read from the publishers' pages when the data was chosen (December 2026); check the sources before
you redistribute anything.

| Data | Licence or terms | Credit and citation |
|---|---|---|
| HRSC+MOLA blended elevation, 200 m v2 (USGS Astropedia) | MOLA part CC0, HRSC part CC BY-SA 3.0 IGO (share-alike); USGS asks to cite the authors | Fergason, Hare, Laura (2018), *HRSC and MOLA Blended Digital Elevation Model at 200m v2*, Astrogeology PDS Annex, USGS; DLR, ESA, FU Berlin (HRSC); NASA GSFC (MOLA) |
| Viking MDIM 2.1 colour mosaic, 232 m | public domain, no use constraints (USGS) | USGS Astrogeology Science Center; NASA/JPL; colourised by NASA Ames |
| THEMIS infrared day v12 and night v14 mosaics, 100 m | public domain (USGS Astropedia); USGS asks to cite the authors | Edwards et al. (2011), doi:10.1029/2010JE003755; NASA/JPL-Caltech/Arizona State University |
| NAIF SPICE kernels: `naif0012.tls`, `pck00011.tpc`, `de440s.bsp`, `mar099s.bsp` | free for anyone to download and use, commercial use included; unmodified kernels may be redistributed; acknowledgement encouraged ([NAIF rules](https://naif.jpl.nasa.gov/naif/rules.html)) | NASA/JPL NAIF |
| Milky Way 2020 (NASA SVS 4851, `milkyway_2020_16k.exr`) | public domain (NASA SVS: its content is public domain unless noted) | NASA/Goddard Space Flight Center Scientific Visualization Studio; Ernie Wright (USRA); from Gaia DR2 (ESA/Gaia/DPAC), Hipparcos-2, Tycho-2, Yale BSC, UCAC3 |
| AT-HYG v4.0 star catalogue | CC BY-SA 4.0 (share-alike) | astronexus/athyg; from Hipparcos and Tycho-2 (ESA), Gaia DR3 (ESA/Gaia/DPAC), Yale Bright Star Catalogue, Gliese-Jahreiss |
| Global CTX mosaic V01, 5 m tiles (on demand) | no licence text found on the publisher's pages; the images are NASA MRO CTX data: cite and acknowledge, fetch one tile at a time | Dickson et al. (2024), *Earth and Space Science*, doi:10.1029/2024EA003555; Caltech Murray Lab; MRO CTX: Malin Space Science Systems, NASA/JPL |
| Human objects and rover traverses (azmth.space) | CC BY 4.0 (every file carries its own `license` and `citation` fields) | "azmth.space Mars mission catalogue", https://azmth.space/mars/data; data from NASA/JPL-Caltech (MMGIS, PDS Imaging Node), Washington University Analyst's Notebook, CNSA / GRAS (Zhurong, CC BY 4.0) |
| Fonts (the only data inside the source) | public domain ("Public domain font. Share and enjoy.") | X11 misc-fixed 6x13 and 10x20 bitmap fonts, compiled into `src/font_data.rs` by `tools/gen_font.py` |

Everything else (sounds, terrain detail below the map resolution, the sky and the pictures) is generated by the program. The files the
game builds from the data (`overview/overview_v1.bin`, the star caches and `milkyway_4k.png` in `sky/`, the JPEG XL tiles in `ctx/`)
are adaptations and keep the terms of their sources, share-alike included; they live in the git-ignored `data/` and must
not be committed. When you share screenshots, credit the agencies and projects above (for example "azmth.space" and
NASA/JPL), and respect the share-alike terms of the CC BY-SA sources.
