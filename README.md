# Mars Rover Operator

An offline game in which you are the operator of a nuclear-powered rover on Mars, sitting on Earth.
Everything you see and do is delayed by the speed of light, real planetary geometry decides when you
can talk to the rover at all, and the pictures are a noisy, old-TV view of what the rover's cameras saw
one light time ago. Real Mars data is used wherever it exists (elevation, colour, infrared, 5 m imagery,
the planets' real positions, the stars, the machines that landed there); where there is no data the game
interpolates and invents plausible detail.

Written in Rust with a software renderer, an SDL2 window and OpenGL presentation (or an SDL software surface).
The 800x600 layout fits windows from 400x300 to 2048x1536. Controls and text are drawn at the displayed size.

## Install, check and repair all game data

Close the game, install the [build and data tools](#requirements) and run this from the repository, on a fresh install or an existing one.

```sh
make ensure-data
```

This builds the game and checks the data in `./data` (or `MARS_DATA`). It downloads missing sources, repairs damaged
files and checks **all installed CTX tiles**, including areas explored outside the preset list. It also picks up
interrupted CTX downloads and conversions. It can take hours.
[Data](#data) describes the checks, the backups and how to resume an interrupted run.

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
  and zoom in real time, from a telescope of one arc second (a 5 m CTX pixel is many screen pixels at 20 km; where the data hold less
  detail than that, their pixels are simply drawn bigger) to a 180 degree fish-eye that
  shows the sky from horizon to horizon: up to 110 degrees the picture is rectilinear like any camera, beyond that a lens bends the
  outer part so that the edge is stretched no more than it is at 110 degrees (the compass tape on top follows the lens). Under
  the picture the readout gives the direction and field of view (in degrees, minutes and seconds, `0°00'36.0"`, the default, or in decimal degrees: the
  Field of view row of the settings page, F8, switches, and a typed aim or `--fov` takes either), the rover's heading, pitch, roll, speed and altitude, and the light in lux and as LV (the
  photographer's light value at ISO 100: 15 is full sun on Earth, a Martian noon is about 13 to 14).
  **The auto camera (key A, or the A AUTO CAM button)** looks around by itself, slowly, so that you can watch the planet like a
  feed that a director runs for you. Between its looks it turns along the skyline (the horizon stays in the picture) at changing
  fields of view (mostly the usual 55 to 90 degrees, now and then a close one or a wide one up to the 180 degree fish-eye, with a
  slow sweep all the way round) and looks up at the sky (the stars at night) or down at the ground; and it goes through **a
  programme of everything there is to show from where the vehicle is**: each thing once before any comes again (a whole round takes
  many hours), what is gone soonest first (a body about to set, an orbiter passing over, the Sun on the skyline, a moon of Mars
  about to go into the shadow of Mars or across the Sun). The rover's programme holds every body that K goes through (the Sun, the
  moons, the planets and their moons, the dwarf planets and asteroids, the relay orbiters, the named stars, the galaxies, nebulae
  and clusters; the stars and the faint points at night), the Milky Way over the land, the sunrise, the sunset and the twilight,
  the clouds, the fog, the dust and the frost when the weather has them, the machines of the catalogue and the places of the New
  game list that are in line of sight however far (as far as the camera draws the ground), what the elevation data show around the
  rover (the peaks and rims that stand over the skyline, the farthest ground, the steepest slope, the land far below), the ground at
  the wheels, the track behind the rover, the highest ridge and the way ahead. What carries the radio link at the moment (the Earth,
  or the relay orbiter) is said so, with the time the data take, and weighs more in the order.
  **A look is a little sequence.** The camera turns to the thing, holds a wide view that shows where it is (a planet with its moons
  beside it), frames it (a disc fills three quarters of the height of the picture, down to the narrowest view of one arc second; a
  machine by its size, a place by 400 m, a galaxy by its size in the catalogue, a star in 1.5 degrees with its surroundings), shows
  it in each kind of picture that has data of it (20 seconds each at the least: Venus in visible light, in the ultraviolet, by its
  temperatures and by radar), then inspects a spot and widens again. Some stops hold **one map texel or one 5 m imagery pixel per
  camera pixel**, using the current picture width and zoom limits. Others take in a little more of the surroundings. The camera
  follows its target in every frame, even when a planet, moon or orbiter crosses a view just one arc second wide. The
  line in the picture says what is shown, why, and what comes next (`AUTO CAMERA: LOOKING AT JUPITER WITH IO AND EUROPA, 37° UP,
  SETS IN 2 H 10 MIN - NEXT: PHOBOS`), and the console says it once for each look. Between the looks the kind of picture changes
  by chance and rarely (never more often than every 15 seconds, the night camera more often after dark). Every movement is smooth:
  the speed and the acceleration are limited on the screen, so a close view moves as slowly as a wide one. A key, a drag, the wheel or
  a typed aim holds the auto camera for 20 seconds and it goes on from where you left the camera; A switches it off. It moves the
  camera only: the clocks, the commands and the delays do not know about it, it stands still in a pause and in a blackout, and it is
  not saved with the game. **It works on the relay orbiters too** (O), each with a programme of its own: there the limb of Mars is
  its skyline, its looks at the ground go straight down to the nadir, and its programme holds the bodies of the sky that Mars does
  not hide (the rover and the other orbiter among them, at the view that shows their 2 m), the places of the New game list and the
  machines of the catalogue on the side of Mars it sees, the highest and the lowest ground, a dust storm and the clouds in view, the
  polar caps, the edge of the night and the night side, the Milky Way, the ground below and the limb ahead. A place is framed with the pixels that
  the global maps give (130 m) and looked at down to the 5 m imagery where its tile is on this computer. **The programme uses its
  slow pace to have the finest data ready**: it asks ahead for the 5 m tiles of the places it is going to show (up to three tiles in
  the queue, one transfer at a time, nothing offline) and for the finer tiles of the sky behind the next star or galaxy, shows other things meanwhile,
  and shows a place as soon as its tile has come. Its other looks at the ground keep pixels of at least 130 m. While the camera
  follows a target (C or K, below) the auto camera waits.
* **A target that the cameras follow (C and F).** C (or the C TARGET button) locks whatever is under the cross in the middle of the
  picture: a place on Mars (where the line of sight meets the ground that the picture shows, worked out from the picture itself, to a
  few centimetres from the rover and to a fraction of a pixel from orbit), a body of the sky (on its disc, or within 12 screen pixels
  of a point: the Sun, a moon, a planet, another vehicle, a named star or galaxy) or a point among the stars (an inertial direction:
  a star with no name, a patch of the Milky Way). The camera then **follows it**: as the rover drives (the camera turns about the
  place it passes), as an orbiter flies over it (the picture turns the shortest way and does not spin round the nadir) and as the sky
  turns (a star stays where it is in the picture). Only the aim follows: + and - zoom as usual, and every camera (all 11 pictures)
  looks at it. Each vehicle has its own target (see "Look through the relay orbiters"): LMO can follow Earth while MPO follows a
  crater and the rover a rock; with the views shared (Ctrl+O) one target goes along to all three. A place
  keeps its longitude and latitude, and its height is that of the finest ground the vehicle on show draws there (finer data that
  arrives later is used at once). F (or F FOLLOW) stops the following and starts it again (the camera turns back to the target);
  a turn by hand (a key, a drag, a typed aim) ends it and says so. The camera lets go of a sky target when it sets or goes behind Mars.
  The overlay says `FOLLOWING ...` or `TARGET ...`, and four magenta corners mark the target where it is in the picture.
  An orbiter keeps a ground target on the far side selected and shows `BEHIND MARS` until the site comes back into view.
* **Forward view (G, the G FORWARD button of the F1 camera page).** The camera looks the way the vehicle goes, in azimuth and
  elevation, and turns with it, at the moment the picture shows: the rover along its heading, tilted up or down with the slope of
  the ground under it (a rover standing still looks the way it faces, level with the ground), an orbiter along its velocity
  over the ground it flies over (the ground turning with Mars, the local horizon under the orbiter: a little up or down where its
  orbit climbs or falls); from the zenith or the nadir G brings the camera down or up to it. Arrows or a drag turn it off to a
  side or up and down and it keeps that offset (the overlay says `FORWARD: LOOKS THE WAY ... GOES, 30.0° RIGHT, 5.0° UP`); each vehicle has its own; G again, or C, F, K and the auto
  camera end it. The map page keeps its heading triangle.
* **A real sky.** Butterscotch daylight, the blue sunset aureole, twilight, dust storms that dim and tint the view,
  clouds (aphelion belt cirrus, volcano clouds, polar hood, fog, noctilucent clouds), Phobos, Deimos, the planets, Earth and its
  Moon, our two relay orbiters and, at night, the stars and the Milky Way (329 570 stars of the AT-HYG catalogue). The cameras
  are 360 degree and look up to the zenith (U) and down (Shift+U: an orbiter's nadir, the rover's lowest: 45 degrees below the horizon, straight down from a camera mast of 5 m or more): by day there are no stars, at dusk the first ones and the planets come out,
  a sunrise or sunset is a matter of waiting for it. K points the camera at the next body (the other vehicles first, then the Sun, Phobos, Deimos, Earth, Jupiter ...
  whatever is above the horizon, Shift+K the previous one; it says how far a vehicle, the Sun, a planet or a moon is; after the bodies of the solar system come the 145 named stars down to magnitude 3
  and the galaxies, nebulae and clusters of the Messier and OpenNGC catalogues, so the sky around them can be looked at and zoomed into: a star stays a
  point of its colour, a galaxy or a nebula is a soft patch of its size, shape and brightness), **follows it as the sky turns** (see the next item) and L puts names and magnitudes on them (distances on the vehicles). The night
  view needs a night: look at the sun elevation in the corner of the picture.
* **The vehicles see each other.** The rover and the two relay orbiters are in each other's skies: the relay orbiters in the
  rover's while they are above its horizon, the other orbiter in an orbiter's while Mars is not between them, and the rover in an
  orbiter's while the orbiter is above its horizon, lit by the Sun or not. K turns to them first and says how far they are, L
  names them with their distances, C on one locks it and F follows it, as any body of the sky: the rover can follow MPO across
  its sky while it drives, and an orbiter can follow the rover over the ground. They are drawn as **black spheres 2 m across**
  in every picture of the others (the rover's stands on the ground at its place, the ground and Mars hide them where they are
  nearer, and so does a moon in front of them: the rover behind Phobos is not seen through it): at 400 km a sphere 2 m across is about one arc second, so LMO overhead fills the most magnified picture of the rover,
  and the rover seen from MPO, some 20 000 km away, is a black disc about 11 pixels across on the lit ground. The equatorial
  orbiter (400 km up) is above the rover's horizon for at most about 19 minutes of every 129, and never beyond about 26 degrees
  of latitude; the polar one (see Two relay orbiters) is a slow one in the sky of the high latitudes for a good part of its
  18.5 hour orbit.
* **The deep sky, in every band.** Zoomed in, the sky behind the stars is drawn from the most detailed map there is for the size
  of a pixel, from the rover and from the orbiters: the 4k picture of the Milky Way for the wide views (towards the edges of a wide picture, where its pixels span less sky, the finer maps that they need, up to a view 180 degrees wide), then the NASA SVS Milky Way
  at 79" and 19.8" a pixel (the 64k map), then the photographic plates of DSS2 (12.9" to 0.8") and Pan-STARRS (0.4" and 0.2", north
  of -30 degrees) down to the narrowest field of one arc second (finer than the finest survey: its pixels are drawn bigger). The near infrared camera sees 2MASS and the ultraviolet one GALEX (both to 0.8"); from
  an orbiter the thermal camera sees the warm dust of the Milky Way at 12 micrometres (AllWISE W3, to 1.6"; from the ground the air
  outshines it, unless Atmosphere in the views is off), and every radar hears the radio sky where no echo comes back: the 408 MHz sky of Haslam with the radio sources of
  NVSS and SUMSS, faint green, brightest towards the centre of the Milky Way. Round a bright star that the game draws itself the
  survey pictures (burnt out, with halos, rings and spikes) give way to the clean maps of the Milky Way. The coarse maps of the bands
  come with the data (`marsrover sky-fetch`, part of `make data`, about 1.9 GB); the finer tiles are downloaded from the CDS HiPS
  servers when a view needs them and kept as JPEG XL in `data/sky/hips`, the badge says `DATA: SKY <survey> O<order> <n> tiles`
  meanwhile and F6 has a SKY line; offline (`MARS_OFFLINE=1`) the most detailed map that is here is used. The surveys are shown
  as they were taken: DSS2 changes colour from plate to plate, and the empty sky of a thermal view, spread over a kelvin or so,
  shows the 1.5 degree squares and the scan stripes of the WISE atlas.
  **Two exposures (X).** A sunlit planet is many thousand times brighter than the night sky, so one exposure that shows the planet
  shows a black sky. With two exposures the sky is drawn as if the planet were not in the picture (its stars, the Milky Way and the
  surveys, metered on the sky alone) and the planet in an exposure of its own on top of it, a picture no real camera takes. It is on for the
  orbiters and off for the rover (whose views are those of a camera in the air); X or the button under the picture switches it for the vehicle on show, and off the picture is exactly the
  one exposure it always was.
* **The bodies of the sky up close.** At the highest zoom (the field of view goes down to one arc second, the floor: the planets and the big
  moons then fill the picture, and the smallest bodies with a map, Charon at about 0.05" and Triton at about 0.13" seen from Mars, are discs some
  30 and 80 pixels across) a body is no longer
  a point of light: **Earth** (about 200 pixels across at 0.01 degree, a gibbous disc with its clouds, oceans and continents),
  Venus, Mercury, the Moon, Phobos, Deimos, **Jupiter** (its belts and spots, 340 pixels across at 0.02 degree), **Saturn with its rings**
  (the Cassini division, the shadow of the planet on the rings and of the rings on the planet), Uranus and Neptune, the large moons
  Io, Europa, Ganymede, Callisto and Titan, and the smaller bodies with a map (Ceres and Vesta; Mimas, Enceladus, Tethys, Dione, Rhea, Iapetus and
  Phoebe; Ariel, Umbriel, Titania, Oberon and Miranda; Triton; Pluto and Charon) are turned, lit globes with the face of their map, and so is **the Sun** (limb darkening, spots);
  Pallas, Juno and Hygiea have no map and are discs of their colour. A
  body is a disc from about two pixels across and a point of light below that, so nothing changes at the usual fields of view. Where the
  map of a body is coarser than the pixels of its disc, its **finer copy** takes over once it is read (a moment later, in the background;
  the map stands in until then, and the light is the same): the Earth 16384 pixels round (2.4 km a pixel; the VIIRS layers of 21 June 2021
  in four quarters of 8192 x 4096 and the 21600-pixel Blue Marble; its relief 21600, all of ETOPO 2022), Mercury 23040 (all of the 665 m
  MESSENGER mosaic and of its relief), the Moon
  8192 (LROC colour) and 11520 for its radar (Mini-RF at its full 32 pixels a degree), Callisto 13312, Ganymede 11520 (all of its
  mosaic), Io 10240, Europa 9216, Vesta 10240 (and its relief), Ceres 7680 (all of its mosaic; its relief 10240), Titan's radar 8192,
  Tethys, Dione, Rhea and Iapetus 2048, and the Sun a picture of 4096 across (all of the SDO frames); Venus' radar has its full 18775
  (Magellan) and Phobos 14400. Each is as fine as the largest disc of its body needs at one arc second over the widest picture (2048
  pixels: Io 9,200 pixels round, Vesta 6,000, Titan 6,200, Rhea 1,800), or as its data are: no map is made smaller than its data
  for the memory. Where the source is finer still, the game reads **native tiles** at close zoom. Run `make bodies ARGS="--repair"`
  after upgrading to build missing tiers from the retained data. These include Titan radar (46080), Vesta colour (26704), the relief
  of Ceres, Vesta, Pluto and Charon, and the original mosaics of the smaller moons. Earth colour and near infrared reach 21600 pixels round
  (the Blue Marble at every one of its pixels in the gaps of VIIRS, VIIRS resampled from its 16384 and counted as no finer), read a
  tile at a time in the background for the part of the disc in view. The finer copy stands in until the native tiles
  arrive. All maps and tiles share the memory budget. At a one-arcsecond field of view, the closest views of Earth
  can span the equivalent of 300,000 pixels around the planet. Jupiter's HST maps are 3600 pixels wide. Tests compare
  each map with its source resolution and its largest apparent disc from 2025 to 2041, including the Blue Marble.
  When one texel covers more than one screen pixel, the game gradually adds **simulated detail**. This includes small
  craters and rough ground on solid bodies (also in the relief and the radar echo of the radar, the lidar and the 3D views),
  clouds on the Earth, a faint haze on Venus and Titan, eddies drawn out along the belts of the giant planets, and some tenths
  of a kelvin to the thermal camera; it is the same at the same place of a body, made from the seed of the game as the
  randomness level says (the fixed one at 0), twice as strong at 1.95 and five times at 2 (the Sun's granulation twice), and
  keeps the light of the disc. Each camera has a
  map of its own: the visible and the low-light camera the colour map, the near-infrared camera a near-infrared one (the oceans of Earth are black in it), the
  ultraviolet camera an ultraviolet one (Earth is a violet haze with bright clouds, Venus has its cloud pattern), the multispectrum picture all
  three, and **the thermal camera shows temperatures**: Earth's from the infrared brightness temperature that the satellite Suomi NPP measured by day and by night
  (cold cloud tops, warm oceans and deserts), Venus's cloud tops from the Akatsuki LIR maps (225 to 250 K), the Sun's from its own picture
  (its effective temperature, darker in the spots and at the limb), the other bodies' from the balance of sunlight and their own heat (an estimate).
  **The radar, the lidar and the 3D views show the bodies too**: the radar camera the radar maps (Venus under its clouds from Magellan, Titan from
  Cassini, the Moon from LRO Mini-RF, the Earth from its relief and seas, the others from their relief and their known radar brightness; the giant planets give no echo, the
  rings of Saturn are bright, the Sun shows its ultraviolet pattern), the lidar and the 3D elevation and slope views the relief of the elevation
  models (Venus GTDR, ETOPO 2022 for the Earth, LOLA for the Moon, MESSENGER, Dawn, New Horizons, Cassini and HRSC for Mercury, Ceres, Vesta, Pluto,
  Charon, Enceladus and Phobos; ten times exaggerated in the shading and the lidar depth, true in the slope colours). The
  exposure follows the body that fills the picture, as the automatic exposure of a real camera does, so Jupiter is a grey disc with its belts and not
  a white blot (the Sun is photographed through the equivalent of a solar filter: a grey disc, a black sky). **K points the camera at a body and follows it**: the sky turns
  about 0.004 degree a second, which carries a body out of a view of one arc second in less than a tenth of a second, so the camera is aimed again at the body at each step (the
  overlay says `FOLLOWING EARTH`) until you move the camera with a key, a drag or a typed aim (zooming does not end it), press F, switch the auto camera on, or the body sets.
  Phobos and Deimos are followed through the shadow of Mars as well (they go dark there, and a message says so; they have not set).
  The places of the bodies and the turn of the sky are those of the very moment of the picture, not of the last few seconds. Where the
  maps (or the moons' kernels) are not on the computer the bodies are what they were: points of light and plain discs (`marsrover check-data` says so).
  The maps are pictures of one day or one mosaic (the Sun's spots are those of the day the picture was taken, the Earth is the Earth of 21 June 2021), see Data.
* **Sensors and charts.** Pressure, air and ground temperature, wind speed and direction, gas composition,
  dust opacity, UV, cosmic radiation, light level (lux and LV), humidity, longitude, latitude, altitude, slope,
  pitch, roll, power, RTG level, light time, distance to Earth and Sun, Mars date (month, sol, time zone), sols
  since the start. **The camera is a reading too:** the height of the point of view on the mast (the rover's; `-` on an
  orbiter), the field of view (in the style of the settings; `U` on its row switches deg min sec / decimal degrees), the heading
  and the tilt of the camera of the vehicle on show, live as the pictures show them. Each sample keeps them as they were when it
  reached Earth, which is when the pictures showed its moment (a sample held on board while there was no way to Earth gets the
  camera of the moment it comes), so the charts draw how the mast, the zoom and the aim went over time, each vehicle its own;
  the samples from before the game was started have the mast but no camera, and a save keeps them all (saves before version 10
  have none). Every reading has a line chart (one sample every 10 s, 2 h of pre-history, scrollable). **The whole history is
  kept, however long the game** (months: a save holds every sample of the rover and of both orbiters, and every line of the
  console): the window is 5 minutes to all of it (keys 1 to 7, + / - or E to type its length), Left / Right / Home move it
  over the past, and E also types how many days before the newest sample it ends (0: the newest), so any day of a game of
  fourteen months can be looked at, for the rover and for each orbiter. A long window draws in each pixel column the lowest
  and the highest reading in it, with a line through their means: fourteen months (3.7 million samples a vehicle) draw in
  about 20 ms, and at once while the window stays. **Log scale:** `L`
  (or the L LOG button) turns a chart into a logarithmic one, for every reading that is never negative: the light level, which
  falls from tens of thousands of lux at noon to 0.0003 lx under the stars, is a flat line near zero on a linear chart and a smooth
  S on a log one. A line at every power of ten (1, 2, 5 between them over a few decades, every digit over less than two), a
  zero reading is drawn on a bottom line marked 0, and the unit keeps the smallest reading readable (0.0003 lx, not 3e-7 klx).
  Temperatures, the altitude, the coordinates, the angles (wind direction, pitch, roll, sun elevation, the heading and the tilt
  of the camera) and the LV, which is a logarithm already, say `L n/a`; the field of view of the camera, from 180 degrees down to
  one second of arc, is the one that needs it most. Each chart has its own scale, remembered in `saves/prefs.txt` (`chartlog`).
* **Commands with real delays.** Up to 10 waypoints per command (a leg is at most 2000 km), SEND, STOP, a speed limit, CANCEL, the
  reductor (T) and the panic key RECOVER (R), both described below. A
  command flies at the speed of light (up to about 22 minutes one way), waits at the rover while there is no
  link and runs in order; you see its state (in flight, received, executing, completed, aborted, cancelled) as
  the news comes back. The COMMANDS SENT table counts every command down twice: AT ROVER is when it gets to the rover, and
  BACK TO OP is when the first news of it is back with the operator, so you know when its effect will be live on your screens.
* **Maps.** 2D maps (colour, infrared by day, infrared by night, elevation, slope) from the whole planet down to 30 m across,
  the driven path, planned and sent routes, slope profile along the plan, click to add a waypoint. Each pixel comes from the finest
  data there: a close map (up to 100 m a pixel) is drawn from the ground model of its place as fine as its pixels (the 5 m CTX
  imagery, which it asks for like a close look from orbit, and the relief that the 3D view shows), at once from the coarser data and
  finer a moment later: the rover's own ground model within some 145 km of the rover, and anywhere else one that is read in the
  background around the middle of the map (with its windows of the global maps for the coarser pixels). Below the 100 m pixels of
  their mosaics the infrared layers show what that ground model says of the ground of each pixel: by day darker ground and ground
  that faces the afternoon Sun are warmer, by night rock and coarse sand are.
* **A machine that can fail.** Maximum 25 km/h on a 52 kW RTG supply, speed limited by terrain, slope, loose
  sand and rock fields; it aborts steep climbs (recoverable), tries to avoid cliffs, and rarely falls (game over).
  The RTG fades with the half-life of plutonium-238, and it is all the power the rover has: the electronics (3.6 kW) and the
  drive (about 18 kW at top speed on firm ground, most of the rest in loose sand or up a slope) take what the decay has left.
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
* **Blackouts.** When no way reaches Earth (see the next item: neither Earth nor a chain of up to two relays is in view),
  or the Sun is in the way, the screen says BLACKOUT for up to a minute and time skips to the moment the link
  returns. Camera pictures of that time are lost; sensor readings and the path are sent when the link is back. No rewind.
  Looking through an orbiter (O) ends a blackout of the rover: an orbiter has no gap of the rover's to black out, and time then runs on second
  for second; turning back to the rover begins the blackout again if its data are still missing.
* **Every way to Earth, up to three vehicles long.** The rover, LMO and MPO each carry data for the others. The data of a vehicle go
  straight to Earth when it sees Earth; otherwise through one of the others that it can reach and that sees Earth; otherwise through both,
  a chain of three (the rover sees one orbiter, that one sees the other, which sees Earth). The rover's ways are tried in the order of the
  time before the chains (direct, LMO, MPO, then the chains), an orbiter's the same way (direct, the other orbiter, the rover, then the chains).
  Each hop adds its light time, a relay adds its own delay (MPO 3 s, the rover 2 s, LMO none) and loses signal (6 dB for the first relay, 3 more for the
  second, the loss of each crosslink, the weaker MPO), so the quality and the data rate of a chain are lower; a link between the two orbiters must pass
  120 km clear of the ground. The top bar says which way the data of the vehicle on show take (`DIRECT`, `VIA LMO`, `MPO+ROVER` ...), and the
  SYSTEM page the whole route.
* **Two relay orbiters.** The first circles Mars 400 km over the equator and never serves the polar regions, where Earth is often
  below the horizon as well. The second flies a long Molniya-type ellipse: a period of three quarters of a sol (18.5 hours, four
  orbits in three sols), eccentricity 0.6, 3356 km above the ground at the closest point and 23591 km at the farthest,
  inclination 63.4 degrees (the critical one, so that the orbit does not turn) and its major axis in the plane of the equator: it
  climbs to 63 degrees of latitude in both hemispheres in every orbit, its four far points over the equator are 90 degrees of
  longitude apart, and no place is left without it. It gives the high latitudes a link when neither Earth nor the first
  relay is in view (the direct link is used first, then the first relay, then this one, then the chains of the item above). It has less powerful equipment: its link is
  weaker (it shows magenta `VIA MPO` in the top bar) and it adds 3 seconds of delay for switching between the satellites and
  processing the data, which builds up slowly when the link changes to it, so that the view of the rover only runs slower for a moment and never jumps.
  Radio level 0 is an ideal link: the quality is 100 % whenever there is a link at all, by this relay too (the delay is still there), and a
  blackout is still a blackout.
* **Look through the relay orbiters (O).** LMO (the equatorial orbiter) and MPO (the polar one) carry the rover's cameras and sensors:
  O (or a click on the clock of the vehicle in the top bar) turns the console to the next of the rover, LMO and MPO, Shift+O to the previous one.
  **Each vehicle keeps its own setup**: its camera (where it looks, the picture, the field of view, the auto camera) always, and by default
  also its target and following (C, F), the body of K, the rows picked on the sensors and objects pages, the units (F2), the map (layer,
  zoom, the place or the following of the vehicle) and the charts (the reading, the window and the log scale); going back to a vehicle
  brings back all of it. Ctrl+O (or the ^O SHARE button on the camera page) shares all but the cameras between the rover, LMO and MPO:
  they go along from vehicle to vehicle, a change made on one is there on the others, and Ctrl+O again gives each vehicle back what it had
  before the sharing. The choice is remembered (`sharevehicles` in the preferences).
  The dates list of the New game form has moments of the orbiters, each five minutes before its event as the console shows it
  (one light time after it happens), to have time to get ready: MPO closest to Mars (3350 km over Tharsis) and farthest from it
  (23 580 km, the whole lit disc), MPO over the spring frost of the north and of the south cap, LMO right over Pavonis Mons and
  over Meridiani Planum, and LMO and MPO at their closest (2957 km). MPO never flies over a pole: its orbit is inclined at the
  critical 63.4 degrees (which keeps it from turning), so 63.4 N and S are as far as it goes, with the pole in view from there.
  An orbiter is a rover in orbit that only looks: every camera mode of the rover (visible, low light, near infrared, ultraviolet, thermal, radar,
  lidar, the composites and the elevation and slope views), the turn and the zoom down to one arc second, K and L, the SENSORS page (its place, height and speed, the thin exosphere, the
  unfiltered sunlight, ultraviolet and cosmic rays, the radiometer reading the ground below), the CHARTS of its own history and the SYSTEM page
  (its power, its way to Earth, which of the others it reaches) are all there. It takes no commands and never moves off its fixed orbit:
  its chemical engines put it there and now fire only to keep it there (station keeping, not the operator's). Its power is an RTG of its own, smaller
  than the rover's 52 kW because it has no drive: LMO 7.5 kW and MPO 7.2 kW when new, sized for its heaviest load with a margin after 50 years,
  fading with the same plutonium-238 half-life from the same start. It uses the rover's electronics (3.6 kW: cameras, sensors, computers, radio),
  250 W to hold its attitude, its relay amplifier (LMO 600 W, the less powerful MPO 350 W) and 300 W of heaters in the shadow of Mars (4.2 to 4.75 kW).
  Sending the plan, the speed limit, the stop, the cancel, the reductor and the panic key R answer `... is a viewer only` there; a plan can be
  made while looking from orbit (on the map) and is sent once the console is back on the rover. **The view from orbit is 3D**: Mars is the
  reference ellipsoid with the relief of the elevation model, ray-marched for every pixel as from a high mountain (a volcano or a canyon wall stands up
  against the limb, slopes are shaded by the Sun), the curve of the planet, the air as a glowing layer over the limb (dust and a thin high haze of ice)
  that veils slanting views, dust storms and ice clouds (the aphelion belt, the polar hoods, the clouds of the volcanoes) from the same weather as the rover's,
  frost of CO2 where the ground is at the frost point, a soft terminator and the night side (dark in the visible, warm or cold in the thermal camera), and the stars, the planets and the Sun beyond the
  limb, with K turning only to the bodies that Mars does not hide. The global maps give the whole planet at once; where a pixel of the picture
  is smaller than 2.5 km, the 200 m elevation and the 232 m colour of that part are read in the background and replace it, and where it is
  finer than 100 m the ground model of the place takes over, with its 5 m imagery (CTX): a tile that is not here yet is downloaded and made in the
  background when you zoom in on it (the cyan box above the log says so), the coarser data magnified meanwhile.
  The overlay says what the middle of the picture looks at (`AIM`), the place below (`BELOW`), the height (`ALT`), and marks the rover, the landers
  and the waypoints on the ground. Each orbiter has a clock of its own: what you see is what its own way to Earth (up to three vehicles long) has brought,
  one light time of that way ago. When it has no way, the last picture is held and its samples wait on board; if nothing of it has ever arrived,
  the picture says `NOTHING FROM LMO HAS COME YET`. The rover drives on and Earth time runs on while you look from above.
* **Human machines.** Landers, rovers, wrecks and entry hardware appear from their landing date (Viking 1976, Pathfinder
  and Sojourner, Spirit, Opportunity, Phoenix, Curiosity, InSight, Zhurong, Perseverance, Ingenuity ...), the rovers
  drive along their real traverses. Find them on the OBJECTS page, on the map and in the camera.
* **Randomness 0..2.** 1 is the default, 0 is fully deterministic (the same game every time), 2 is the most random;
  any value in between works (`--random-level 0.755`, or typed into the New game form). Weather, storms, terrain detail and
  hazards follow it. The level belongs to the game and is saved with it. Above 1 planet-wide dust storms come now and then in
  years that history did not have them (a chance of a quarter a Mars year at 2). Up to 1.95 the world is otherwise as it always
  was; from 1.95 to 2 the **extreme mode** comes in (the level is called `extreme` at 2): the pressure jumps by some per cent
  within minutes, squalls of two to three times the wind come out of nowhere and the wind turns round, walls of dust come and go
  within the hour, planet-wide storms come in three Mars years of four (up to optical depth 12), clouds of any kind at any height
  and season, the oxygen, argon and nitrogen swing by tens of per cent and tint the sky redder or bluer, the thaw of the polar
  caps blows three times as hard and breaks three times as many gas jets out of the ice, a thawing crust gives way four times as
  often, the ground is rougher and strewn with up to three times the boulders in patches of a few hundred metres, the air warms
  and cools by ten degrees and more within half an hour (the ground by some degrees), the water vapour comes and goes, dust
  devils come five times as often and twice as strong, the cosmic rays swing by a quarter within hours, and solar particle
  events come twenty times as often, many of them like the X12 flare of 2024 and the strongest five times that.
* **Solar particle events.** Those of the history come at every level: the Halloween storms of October 2003 (the event that
  ended Mars Odyssey's MARIE, some 15 times the cosmic rays; no instrument measured the surface then, so its levels are an
  estimate), the storm of September 2017 (Curiosity's RAD saw two to three times the dose of the cosmic rays for half a day,
  some 0.5 mGy in all, and the shock that followed swept part of the cosmic rays away for days) and the X12 flare of 20 May 2024
  (8.1 mGy at Curiosity in all, the most since its landing, some 30 times the dose equivalent of the cosmic rays); the shapes of
  both follow RAD's measurements and the doses they leave in the game are those it measured; random ones come as often as the activity of the Sun
  and the randomness level make them. An event raises the dose of the rover (some 800 uSv/h at the height of the 2024 flare)
  and far more that of the orbiters above the air (some 17 mSv/h then), adds noise to every radio link, and the strongest (12
  times the cosmic rays or more) blind the star trackers of the relays for the first hour, as the 2024 flare blinded Mars
  Odyssey's star camera: the orbiters pass nothing on and the rover has only its direct link to Earth (`RELAYS BLINDED BY SOLAR
  PARTICLES` while Earth is not up). The particles hit the sensors of the cameras: white specks and short streaks in every
  picture, as in Curiosity's Navcam pictures of May 2024, thirty times as many on an orbiter. The SENSORS page names the event.
  The three events are in the list of dates of the New game form (Shift+F7 / F8), each at its height. The form's THIS START
  panel and its best date (F4, `--date best`) have the link the game will start with, events included: those of the history
  always, the random ones too at level 0 or with a typed seed (otherwise they are not known before the game starts).
* **Camera mast 0..150 m.** An extremely stiff mast lifts all the cameras and sensors of the rover's view up to 150 m above
  it (the rover itself is not drawn). The height at the start is `--camera-elevation M` or the **Camera mast** field of the New
  game form (remembered for the next game); in the game it is a command like a drive: the COMMANDS page sets it (`;` and `'`
  step it by a metre, Shift by ten, Ctrl by a tenth, Shift+E or its TYPE button types it), M sends it; it reaches the rover a light time later, the mast
  moves at 0.15 m/s (0 to 150 m in 1000 s) whether the rover drives or not, and the pictures show it a light time after that
  (`POV` after `ALT` on the line under the rover's picture is the height they show). A newer mast command replaces the one that has not finished, CANCEL stops the mast where it is. From 5 m up the camera turns
  straight down (Shift+U), below it 45 degrees down as on the rover. The radio relays need a **line of sight** from the top of the
  mast: a ridge or the wall of a crater that hides an orbiter or Earth from the rover may not from 150 m up (the terrain mask
  is worked out in 2-degree steps, as far as the horizon of the height).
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
  are chosen once, at the start (the New game form). The switch also adds a SETTINGS row after the max slope, **Atmosphere in the
  views** (on by default; Enter, Left/Right or a click turn it off): off, the cameras of the rover and of both orbiters see
  Mars as if it had no air, for the clearest views (with radio level 0, the best pictures the data can give): no haze or dust
  over distant ground, no fog, clouds or dust storms in the pictures, no glow over the limb, a black daytime sky with the stars
  and the bodies of the sky undimmed. The ground keeps the light the weather lets through to it, and the weather and every
  reading stay as they are; the pictures say `NO ATMOSPHERE`. It is for the run only: never saved, not in the New game form,
  no command line option, and without the switch the row is not there and the air is always shown.
* **Units.** Metric with the best fitting prefix by default (a dose rate of 5e-8 Sv/h reads `50.0 nSv/h`), switch
  to imperial or plain SI, or change every single unit on the SETTINGS page.
* **Old-TV look and Mars sound.** Snow, torn lines, dropouts, hum bars and colour bleed grow as the radio link
  gets worse (the SETTINGS page draws them off, very light, light, normal or heavy; radio level 0 draws none, not even
  on the screen of a solar conjunction or of a camera with no picture, which then stay clean and do not flicker, and below
  level 1 much less of them, a quarter at 0.5); wind and dust are heard through the rover's microphone. `,` makes it quieter, `.` louder (a percent a press,
  Shift: 5 %, Ctrl: a tenth of a percent), `/` mutes, and the buttons next to MENU and PAUSE at the top do the same; `--no-sound` never opens the sound system.
* **Save and load at any time**: 20 slots plus an autosave of every game (on exit, and every N minutes of play in the
  background when `--autosave N` or the AUTOSAVE field of the new game form asks for it); F9 saves at once, Esc then S / L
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
  passes the tests and plays (an independent review did that on Debian). Both release targets also build on macOS
  (Apple silicon) with Rust, the Xcode Command Line Tools and `brew install pkgconf sdl2 cmake`.
  Neither build needs the game data. `make test` and `make lint` also work without it.
* The libjxl command line tools `cjxl` and `djxl` (packages `libjxl-tools`, `libjxl`, `jpeg-xl`). **The data is stored as JPEG XL**
  (see Data below), so `djxl` reads the elevation model, the maps and the 5 m imagery back and `cjxl` makes them when the data is
  downloaded, converted or fetched while you drive. Without `djxl` the game has nothing but the original files that were not converted yet
  (`marsrover check-data` says so), and without `cjxl` a new 5 m tile cannot be made: the 232 m colour map is used instead.
* `python3` (3.7 or newer) and `curl` to download the data, and room for it: about 69 GB to download (63 GB the core set, 6 GB the pictures of the
  planets, moons and small bodies, the kernels of their orbits and the catalogue of galaxies), of which about 28 GB stay once
  everything is stored as JPEG XL (each original is deleted as soon as its replacement is proven), plus the 5 m tiles of the 89
  places of the New game list that `make data` fetches too (81 tiles, about 146 GB to download, about 24 GB kept) and about 300 MB
  for every other 5 m tile you play on (see Data below).
* For the maps of the bodies that `make data` makes (as `make bodies`): Python 3 with numpy, OpenCV, Pillow and SciPy, and the GDAL
  command-line tools (`gdal_translate`, `gdalinfo`, with NetCDF support).

From a bare machine to a first start:

```bash
pkg install rust sdl2 pkgconf libjxl curl python3 git py312-numpy py312-pillow py312-scipy opencv gdal                  # FreeBSD (or Rust from rustup)
sudo apt install build-essential pkg-config libsdl2-dev libjxl-tools curl python3 git python3-numpy python3-opencv \
    python3-pil python3-scipy gdal-bin                                                                                # Debian, Ubuntu (Rust from rustup.rs)

git clone https://github.com/lukaszgryglicki/mars && cd mars
make ensure-data    # install and verify everything, also safe to repeat after an interruption
make check-data     # what is on this computer, what the game does without the rest, what is still to download
make run            # builds the optimized binary, then plays
```

`make data ARGS="naif0012 pck00011 de440s mar099s dem"` (11.5 GB) fetches the least that starts the game, the planet kernels and the
elevation model; `make check-data` says what each file that is still missing would add.

## Build and run

`make release` and `make static` tune for the build machine's CPU by default. Both use optimization level 3,
full Rust link-time optimization and one code generation unit. For a generic CPU on the same architecture and
operating system, use `make release RUSTFLAGS=` or `make static RUSTFLAGS=`.

`make static` also needs CMake (`cmake`), C/C++ compilers and the development headers for your display and OpenGL.
It links the bundled SDL2 into the executable. The system runtime and display, OpenGL and audio drivers stay
dynamic. Game data and tools such as `djxl`, `cjxl` and `curl` stay separate.

```bash
make data       # everything the game needs, from a fresh clone: the planetary data (about 67 GB to download), the maps of the bodies and the
                # 5 m tiles of the 89 places of the New game list (81 tiles, about 146 GB to download); run it again at any time: it only
                # fetches and makes what is missing, then says what is there (check-data). See Data below
make release    # only compile the final optimized binary: target/release/marsrover (make build is the same); then ./target/release/marsrover play
make static     # optimized build with SDL2 linked in, then ./target/static/marsrover play
make            # tests, then the release build
make run        # build if needed, then play: target/release/marsrover play
make run ARGS="--new --lon 137.4417 --lat -4.5895 --date best --random-level 0.755"
make selftest   # walk through the menus, console pages, camera modes, map layers and a blackout without a window; check and time them, pictures in shots/selftest
make lint       # cargo clippy --all-targets
make check-data # which data files and tools are on this computer, what the game does without the missing ones, what is still to download
make data-validation  # check-data --all --verify: fails when anything is missing, and decodes every chunk of every 5 m tile to find damaged ones
make clean-data CONFIRM=yes   # deletes the whole data folder, so that make data fetches and makes it all again (without CONFIRM=yes it only says how big it is)
make saves      # lists the saved games (the autosave of every game, the slots 1 to 20)
make clean-saves  # deletes every saved game; the preferences stay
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
| `--camera-elevation M` | the height of the camera mast at the start, 0 .. 150 m, default 0 (the New game form starts with it); a mast command changes it in the game |
| `--allow-params-edit` | the SETTINGS page may change the random level, the radio level and the max slope while playing, and shows the atmosphere and useful view time controls; off by default, fixed for the run |
| `--seed N` | the same number repeats a random game |
| `--lon L --lat L` | start place, e.g. `137.4417`, `137d26m30sE`, `-4.5895`, `4d35m22sS` or `random` |
| `--date D` | start moment in UTC, `random` or `best` |
| `--new` | skip the menu and start with these values |
| `--fullscreen`, `--software` | F11 switches full screen on or off. Use `--software` to present without OpenGL |
| `--size WxH` | window: 400x300, 512x384, 640x480, 800x600 (the default), 1024x768, 1600x1200 or 2048x1536 (the largest); remembered |
| `--resolution R` | camera picture: `auto`, `low` 320x168, `medium` 480x252, `high` 640x336, 800x420, 1024x538, 1280x672, 1536x806, 1600x840 or 2048x1075 (the largest); remembered. `auto` adjusts to rendering time up to the available pixels |
| `--memory-cap N` | shared working budget in GiB, minimum 1, default 32. Applies to any command. `MARS_MEMORY_CAP` sets the default for a process and its children |
| `--no-sound` | silent: the sound system is never opened (no sound card needed) |
| `--autosave N` | autosave every N minutes of play, written in the background while the game goes on: 0 (none, the default) or 10 and more; the AUTOSAVE field of the new game form starts with it and sets it for the rest of the run. The game is saved when the program ends either way |
| `--frames N --screenshot F.png` | leave after N frames and save the last picture |
| `--data DIR`, `--saves DIR` | data and save folders (`$MARS_DATA`, `$MARS_SAVES`; default `./data` and `./saves`); `--data` also goes with `prepare-sky`, `prepare-overview`, `ctx-fetch`, `ctx-import`, `convert-data` and `check-data` |

F11 and `--fullscreen` center the largest 4:3 view that fits, up to 2048x1536. The game presents at most 60 frames
per second. The camera occupies part of that view, up to 2048x1075. A fixed camera setting stays selected across
window changes. If its image would exceed the available pixels, the camera renders at the smaller size.
A smaller camera image can be enlarged. The controls and simulation continue while a new exposure is in progress.

On Xfce with X11, `./power-save-display.sh off` keeps the display awake for long tests. It stops Xfce Power Manager,
including its battery and lid handling. Run `./power-save-display.sh on` to restart it and enable Xorg blanking and DPMS.

With `--allow-params-edit`, F8 offers **Useful view time for detail** (0 to 60 seconds, default 2). Adjust it
in 0.05 s steps (Ctrl for 0.01 s, Shift for 1 s). Higher values filter more detail during fast motion and defer
more short-lived downloads. Stopping or tracking a target with C brings back fine detail. Zero disables motion
filtering and requests full detail on every exposure. This can take longer per frame. The camera resolution
setting still applies. During small turns and zooms, the rover camera can reuse overlapping terrain from its
last detailed view. The camera samples the center directly and redraws the full view when you stop.

The memory budget covers shared map and image caches, their active references, terrain, and estimated rendering,
decoding and conversion buffers. The game evicts idle data first. Leave room for the operating system, ZFS,
graphics drivers and external tools. The budget cannot enforce a hard limit on process memory.
Use `MARS_OFFLINE=1` to play with the installed imagery, `MARS_SHOTS` to choose the F12 folder and `MARS_TRACE=1`
for loading and tile timings. `MARS_JXL_DISTANCE` sets JPEG XL quality for new conversions (default 1.5, lower
values use more space).

Without a window, `marsrover screenshot --out F.png --page 3 --map-zoom 3 --lon 137.4417 --lat=-4.5895 --advance 70`
renders one console page (`--screen menu|setup|help`, `--overlay pause|help|saves`, `--mode 1..11`, `--az --el --fov` with `--el 90`
the zenith and `--fov` from one arc second to 180 degrees (decimal degrees, or degrees, minutes and seconds as in `36s` or `0:0:36`), `--labels` to name the sky bodies, `--vehicle lmo|mpo` to look through a relay orbiter (straight down
at first, `--el` down to -90; it waits for the close maps of the place it looks at), `--map-layer`, `--map-zoom 0..11` or `--map-km 0.03..4000`,
`--chart`, `--chart-window 1..7`, `--radio-level`, `--allow-params-edit`, `--size WxH` to draw it at the pixels of a window of that size and `--resolution R` for the camera picture); `marsrover selftest` walks through the menus, the eight console pages, every camera mode and map
layer, the auto camera, the telescope (K at each body that is up, at the highest zoom, five seconds of play, the camera must still follow it), the pause and save screens, a polar cap, the pole, a blackout
and the orbiters (O to LMO, its view from orbit and a close look, O to MPO and its sensors, O back to the rover).

## A first mission

Nothing waits for you and nothing is faster than light: the clock runs one second per second, and a command takes minutes to
reach the rover and its news as long to come back. A first drive, in about a quarter of an hour:

1. **Start.** `make run`, then New game: F7 / F8 pick a place (Gale is a fine first one; 89 are listed), Shift+F7 / F8 a moment of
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

## Examples

Every line starts a new game at once (`--new` skips the menu) at a place and a moment, some with the levels of the game; paste
one into a shell after `make release`. A longitude is east positive, from -180 to 360, or written `137d26m30sE`; a latitude runs
to exactly 90 north or south; a date is UTC (`2026-04-25T03:50:00Z`, `2026-04-25 03:50:00` or just the day, from 1970 up to now),
`random` or `best`. The New game screen has the same places (F7 / F8) and moments (Shift+F7 / F8), and every value can be typed
into its field. The dates were chosen with the real start of a game: all of them begin with a working radio link (direct, or
through a relay) except the landing of Curiosity (Earth is still below the horizon) and the three solar conjunctions (the Sun is
in the way), which start in a blackout and wait, as the real mission would. `make data` fetches the 5 m tiles of all the 89 places of
the New game list, so each of them starts at once; anywhere else, where a 5 m tile of the ground is not on this computer, the game
downloads it in the background while you play (when it is online) and uses the 232 m map until it arrives (`marsrover ctx-fetch
all-places` fetches the tiles of the list on its own).

### Landing days

```bash
# Viking 1 sets down in Chryse Planitia: the first pictures from the ground (20 July 1976)
./target/release/marsrover play --new --lon -47.9497 --lat 22.2697 --date 1976-07-20T11:53:06Z

# Viking 2 in Utopia Planitia, 47.7 N (3 September 1976); frost covered the stones the next winter
./target/release/marsrover play --new --lon 134.2809 --lat 47.6673 --date 1976-09-03T22:37:50Z

# Pathfinder lands on airbags in Ares Vallis at 3 in the morning local time: a night start, with Sojourner still
# inside
./target/release/marsrover play --new --lon -33.22 --lat 19.13 --date 1997-07-04T16:56:55Z

# Spirit, the first of the twin rovers, in Gusev crater (January 2004)
./target/release/marsrover play --new --lon 175.4729 --lat -14.5684 --date 2004-01-04T04:25:00Z

# Opportunity bounces into a small crater on Meridiani Planum three weeks later
./target/release/marsrover play --new --lon -5.5265 --lat -1.9462 --date 2004-01-25T04:54:00Z

# Phoenix at 68 N, where it dug into the ice just under the soil (May 2008)
./target/release/marsrover play --new --lon -125.75 --lat 68.22 --date 2008-05-25T23:38:00Z

# Curiosity and the sky crane in Gale crater: Earth is still below the horizon, so the game starts in a blackout and
# waits
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2012-08-06T05:17:57Z

# InSight on the smooth lava of Elysium Planitia (November 2018)
./target/release/marsrover play --new --lon 135.6234 --lat 4.5024 --date 2018-11-26T19:44:52Z

# Perseverance in Jezero crater: Earth is just above the horizon and the link runs through the polar relay (February
# 2021)
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2021-02-18T20:43:38Z

# Ingenuity's first flight, 19 April 2021, a short walk from the landing site
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2021-04-19T07:34:00Z

# Zhurong, the first Chinese rover, on the plains of Utopia (May 2021)
./target/release/marsrover play --new --lon 109.925 --lat 25.066 --date 2021-05-14T23:00:00Z

# Mars 6 falls silent as it lands in Samara Valles, the first lander to send data from the descent (12 March 1974)
./target/release/marsrover play --new --lon -19.42 --lat -23.9 --date 1974-03-12T09:11:05Z

# The day the Mars Polar Lander was lost, at 76 S near the south pole (3 December 1999)
./target/release/marsrover play --new --lon 165 --lat -76 --date 1999-12-03T20:15:00Z
```

### Where the rovers drove

```bash
# Opportunity at the rim of Victoria crater (September 2006)
./target/release/marsrover play --new --lon -5.5072 --lat -2.0531 --date 2006-09-27T05:10:00Z

# Opportunity reaches Endeavour crater (August 2011)
./target/release/marsrover play --new --lon -5.3609 --lat -2.2368 --date 2011-08-09T21:30:00Z

# Opportunity's last word from Perseverance Valley, with the 2018 dust storm closing in (10 June 2018)
./target/release/marsrover play --new --lon -5.3491 --lat -2.3315 --date 2018-06-10T15:10:00Z

# Spirit on Home Plate (February 2006)
./target/release/marsrover play --new --lon 175.5256 --lat -14.5996 --date 2006-02-07T15:00:00Z

# Spirit's last downlink, stuck in the sand (March 2010)
./target/release/marsrover play --new --lon 175.5254 --lat -14.6004 --date 2010-03-24T21:10:00Z

# Curiosity at Gediz Vallis Ridge on Mount Sharp (August 2023)
./target/release/marsrover play --new --lon 137.4008 --lat -4.773 --date 2023-08-14T18:00:00Z

# Curiosity on Mount Sharp, near the end of its mapped traverse (sol 5107, December 2026)
./target/release/marsrover play --new --lon 137.3886 --lat -4.8271 --date 2026-12-05T05:00:00Z

# Perseverance at the Three Forks sample depot (January 2023)
./target/release/marsrover play --new --lon 77.4084 --lat 18.4534 --date 2023-01-28T18:00:00Z

# Perseverance at Cheyava Falls (July 2024)
./target/release/marsrover play --new --lon 77.3052 --lat 18.4975 --date 2024-07-22T05:20:00Z

# Ingenuity's last hop (January 2024)
./target/release/marsrover play --new --lon 77.3225 --lat 18.4973 --date 2024-01-20T05:20:00Z

# Zhurong's last fix before the winter silence (April 2022)
./target/release/marsrover play --new --lon 109.9124 --lat 25.0605 --date 2022-04-12T20:00:00Z

# Sojourner at Barnacle Bill, the first rock read on Mars (July 1997)
./target/release/marsrover play --new --lon -33.22 --lat 19.13 --date 1997-07-08T03:10:00Z

# Mount Sharp in the X12 flare of 20 May 2024: the highest dose since Curiosity landed (F2, radiation)
./target/release/marsrover play --new --lon 137.85 --lat -5.08 --date 2024-05-20T07:45:00Z

# Endeavour crater on the day Opportunity landed (it reached the rim seven years later)
./target/release/marsrover play --new --lon -5.23 --lat -2.28 --date 2004-01-25T04:54:00Z

# Home Plate on the day Spirit landed, two years before it drove up onto it
./target/release/marsrover play --new --lon 175.53 --lat -14.64 --date 2004-01-04T04:25:00Z

# Ma'adim Vallis, the valley that fed Gusev, on the day Spirit landed at its mouth
./target/release/marsrover play --new --lon 177.19 --lat -22.42 --date 2004-01-04T04:25:00Z
```

### Volcanoes and the high ground

```bash
# The summit of Olympus Mons, 21.2 km up: the highest ground on Mars
./target/release/marsrover play --new --lon -133.42 --lat 17.36 --date 2026-06-01T23:50:00Z

# The floor of the Olympus caldera, 20 km up
./target/release/marsrover play --new --lon -133.8 --lat 18.65 --date 2025-03-02T16:30:00Z

# Olympus Mons during the great dust storm Mariner 9 found in 1971: the volcano stands above the dust
./target/release/marsrover play --new --lon -133.42 --lat 17.36 --date 1971-11-16T23:50:00Z

# Ascraeus Mons, 18 km up
./target/release/marsrover play --new --lon -104.6 --lat 11.74 --date 2026-02-10T20:20:00Z

# Pavonis Mons, 14 km up, exactly on the equator
./target/release/marsrover play --new --lon -113.06 --lat 0.02 --date 2025-09-15T20:30:00Z

# Arsia Mons, the southern one of the three Tharsis volcanoes
./target/release/marsrover play --new --lon -121.42 --lat -8.84 --date 2024-12-12T14:30:00Z

# Elysium Mons, a volcano 14 km up
./target/release/marsrover play --new --lon 146.66 --lat 24.6 --date 2026-08-01T20:30:00Z

# Alba Mons, the widest volcano: a dome so low that you hardly see you are on it
./target/release/marsrover play --new --lon -109.6 --lat 40.5 --date 2025-06-30T19:20:00Z

# Apollinaris Mons, a volcano beside Gusev (a moment of the past year, with a link and an afternoon sun)
./target/release/marsrover play --new --lon 173.6 --lat -8.92 --date best

# The foot of the Olympus Mons scarp, the cliff of up to 8 km round the volcano
./target/release/marsrover play --new --lon -128.9 --lat 18.65 --date best

# Tharsis Tholus at noon in northern summer (Ls 90), under the aphelion cloud belt
./target/release/marsrover play --new --lon -90.8 --lat 13.4 --date 2025-05-29T23:01:00Z

# Hecates Tholus at sunrise in northern summer: a volcano with young glacial deposits
./target/release/marsrover play --new --lon 150.2 --lat 32.1 --date 2025-05-29T23:01:00Z

# Albor Tholus and its deep caldera, Tyrrhenus Mons worn into valleys, Hadriacus Mons on the rim of Hellas
./target/release/marsrover play --new --lon 150.4 --lat 18.8 --date best
./target/release/marsrover play --new --lon 106.5 --lat -21.4 --date best
./target/release/marsrover play --new --lon 91.8 --lat -32.1 --date best
```

### Basins and canyons

```bash
# The floor of Hellas, 8.5 km down: the lowest ground and the thickest air
./target/release/marsrover play --new --lon 62.14 --lat -32.8 --date 2025-10-11T00:50:00Z

# Hellas in the dust storm of 2001, which began right there in late June
./target/release/marsrover play --new --lon 62.14 --lat -32.8 --date 2001-07-31T14:00:00Z

# Lyot crater, 7 km down in the northern plains, in northern summer
./target/release/marsrover play --new --lon 29.16 --lat 50.58 --date 2025-06-30T10:10:00Z

# Argyre Planitia, a southern basin 5 km down
./target/release/marsrover play --new --lon -44.66 --lat -44.84 --date 2026-03-15T14:40:00Z

# Isidis Planitia, an impact basin 5 km down
./target/release/marsrover play --new --lon 84.86 --lat 12.58 --date 2024-02-04T14:00:00Z

# Acidalia Planitia, a dark northern plain
./target/release/marsrover play --new --lon -21 --lat 49 --date 2025-01-21T08:50:00Z

# Melas Chasma in Valles Marineris, the canyon floor between its high walls
./target/release/marsrover play --new --lon -73 --lat -10.3 --date 2025-07-07T21:00:00Z

# Melas Chasma again, in the global dust storm of 2018
./target/release/marsrover play --new --lon -73 --lat -10.3 --date 2018-07-05T11:30:00Z

# Coprates Chasma, a canyon floor 5.8 km down
./target/release/marsrover play --new --lon -57.76 --lat -14.36 --date 2025-12-01T18:20:00Z

# Candor Chasma, with its layered hills
./target/release/marsrover play --new --lon -71.2 --lat -6.04 --date 2024-08-08T02:10:00Z

# Ius Chasma, the western end of the canyons
./target/release/marsrover play --new --lon -83.26 --lat -7.22 --date 2023-05-05T17:00:00Z

# Noctis Labyrinthus, the maze of canyons
./target/release/marsrover play --new --lon -100 --lat -7 --date 2022-10-10T07:20:00Z

# Eberswalde delta, an old river delta inside a crater
./target/release/marsrover play --new --lon -33.7 --lat -23.9 --date 2021-09-10T09:40:00Z

# Nili Patera, dark dunes on a volcano in Syrtis Major
./target/release/marsrover play --new --lon 67.3 --lat 8.9 --date 2020-06-06T21:30:00Z

# Oxia Planum, the ExoMars landing region
./target/release/marsrover play --new --lon -24.5 --lat 18.2 --date 2022-03-03T02:40:00Z

# Airy-0, the little crater that defines longitude zero
./target/release/marsrover play --new --lon 0 --lat -5.07 --date 2024-04-04T11:30:00Z

# Hebes Chasma, a closed canyon with a mesa in it, and Ophir Chasma below its layered mounds
./target/release/marsrover play --new --lon -75.59 --lat -1.38 --date best
./target/release/marsrover play --new --lon -72.15 --lat -3.48 --date best

# Juventae Chasma in the solar particle storm of September 2017: two to three times the dose of the cosmic rays (F2)
./target/release/marsrover play --new --lon -61.5 --lat -4.3 --date 2017-09-11T08:00:00Z

# Eos Chasma, the eastern end of Valles Marineris, in the global dust storm of 2001
./target/release/marsrover play --new --lon -40 --lat -12 --date 2001-07-31T00:00:00Z

# Echus Chasma under its 4 km cliffs, the head of Kasei Valles
./target/release/marsrover play --new --lon -79.9 --lat 1.0 --date best

# Kasei Valles, the largest outflow channel, at dusk at perihelion (Ls 251)
./target/release/marsrover play --new --lon -65 --lat 24.6 --date 2026-03-26T03:23:00Z

# Aram Chaos, Nanedi Valles, Nirgal Vallis and Mangala Valles: blocks, a winding canyon, a sapped valley, an outflow channel
./target/release/marsrover play --new --lon -21 --lat 2.6 --date best
./target/release/marsrover play --new --lon -48.4 --lat 5.1 --date best
./target/release/marsrover play --new --lon -42 --lat -28 --date best
./target/release/marsrover play --new --lon -151.2 --lat -11.4 --date best

# Athabasca Valles, the youngest flood channel, on the day of the closest approach of 2020
./target/release/marsrover play --new --lon 155.4 --lat 9.0 --date 2020-10-06T23:48:00Z

# Cerberus Fossae, the faults InSight's marsquakes came from
./target/release/marsrover play --new --lon 166.4 --lat 11.3 --date best

# Medusae Fossae, ridges of soft rock carved by the wind; Gorgonum Chaos in southern summer (Ls 270)
./target/release/marsrover play --new --lon -163 --lat -3.2 --date best
./target/release/marsrover play --new --lon -170.6 --lat -37.4 --date 2026-04-25T03:50:00Z
```

### Craters, layers, gullies and dunes

```bash
# Holden crater's lake beds and Mawrth Vallis's clays, two landing sites that were almost chosen
./target/release/marsrover play --new --lon -34 --lat -26 --date best
./target/release/marsrover play --new --lon -19 --lat 24 --date best

# Huygens and Schiaparelli, two craters of some 460 km of the highlands
./target/release/marsrover play --new --lon 55.6 --lat -13.9 --date best
./target/release/marsrover play --new --lon 16.77 --lat -2.71 --date best

# Becquerel's rhythmic layers and Danielson's layers worn by the wind, in Arabia Terra
./target/release/marsrover play --new --lon -8 --lat 21.9 --date best
./target/release/marsrover play --new --lon -7 --lat 7.9 --date best

# Hale crater's gullies before dawn in the global dust storm of 2018
./target/release/marsrover play --new --lon -36.4 --lat -35.7 --date 2018-07-05T00:00:00Z

# Newton crater in southern summer (Ls 270), when the dark streaks grow on its warm slopes
./target/release/marsrover play --new --lon -158.1 --lat -40.8 --date 2026-04-25T03:50:00Z

# The Russell crater megadune: bare in southern summer (Ls 270), frosted in southern winter (Ls 90)
./target/release/marsrover play --new --lon 12.9 --lat -54.4 --date 2026-04-25T15:20:00Z
./target/release/marsrover play --new --lon 12.9 --lat -54.4 --date 2025-05-30T14:21:00Z

# Richardson crater's dunes at the southern spring equinox (Ls 180), when they start to defrost in spots
./target/release/marsrover play --new --lon 179.4 --lat -72.4 --date 2025-11-30T04:07:00Z

# Galle, the crater with the smiling face, in southern summer
./target/release/marsrover play --new --lon -30.9 --lat -50.9 --date 2026-04-25T18:30:00Z

# Lomonosov, a 150 km crater of the northern plains, at noon at the northern spring equinox (Ls 0)
./target/release/marsrover play --new --lon -9.3 --lat 65 --date 2024-11-12T09:32:00Z

# Terby crater's layers on the rim of Hellas, at night in the global dust storm of 2001
./target/release/marsrover play --new --lon 74.1 --lat -27.9 --date 2001-07-31T00:00:00Z

# Tooting, Zunil and Mojave: young craters on lava plains, with countless secondaries, with fans down the walls
./target/release/marsrover play --new --lon -152.2 --lat 23.2 --date best
./target/release/marsrover play --new --lon 166.2 --lat 7.7 --date best
./target/release/marsrover play --new --lon -33 --lat 7.5 --date best
```

### The poles and the ice caps (up to exactly 90 degrees)

```bash
# The north pole at northern midsummer (Ls 90): the Sun circles the sky at 25 degrees all day
./target/release/marsrover play --new --lon 0 --lat 90 --date 2025-05-29T23:01:00Z

# The north pole in midwinter (Ls 270): polar night, the stars and a link through the polar relay
./target/release/marsrover play --new --lon 0 --lat 90 --date 2026-04-25T03:50:00Z

# The north pole at the spring equinox (Ls 0): the Sun just skims the horizon
./target/release/marsrover play --new --lon 0 --lat 90 --date 2024-11-12T09:32:00Z

# The south pole at southern midsummer (Ls 270): the Sun never sets
./target/release/marsrover play --new --lon 0 --lat -90 --date 2026-04-25T03:50:00Z

# The south pole in the polar night of southern winter (Ls 87), with a link through the polar relay
./target/release/marsrover play --new --lon 0 --lat -90 --date 2023-07-05T15:00:00Z

# At the south pole every longitude is the same place; 89.99 S is 600 m from it
./target/release/marsrover play --new --lon 123 --lat -89.99 --date 2026-04-25T03:50:00Z

# Planum Australe, the layered deposits of the south, at perihelion (Ls 251)
./target/release/marsrover play --new --lon 0 --lat -87 --date 2026-03-26T03:23:00Z

# The edge of the north polar cap (Planum Boreum) at the spring equinox
./target/release/marsrover play --new --lon 0 --lat 80 --date 2024-11-12T09:32:00Z

# Korolev crater, 73 N: an 82 km crater full of ice, at northern midsummer
./target/release/marsrover play --new --lon 165 --lat 73 --date 2025-05-29T23:01:00Z

# Phoenix's latitude in northern midwinter (Ls 270): polar night, with a link through the polar relay
./target/release/marsrover play --new --lon -125.75 --lat 68.22 --date 2026-04-25T03:50:00Z

# The Mars Polar Lander region (76 S) in southern spring (Ls 256), the season in which the south polar cap retreats
./target/release/marsrover play --new --lon 165 --lat -76 --date 1999-12-03T20:15:00Z

# 86 N in the northern autumn: the first starry night of the polar winter, with a link
./target/release/marsrover play --new --lon 45 --lat 86 --date 2026-01-29T15:40:00Z

# The polar nights and days of the dates list (Shift+F7 / F8), each with a link from the start; at night X takes two exposures,
# the sky as if the ground were not in the picture
# North polar night: midwinter at the pole, the Sun 25 degrees down all sol, the stars, the link via MPO
./target/release/marsrover play --new --lon 0 --lat 90 --date 2026-04-25T03:50:00Z
# South polar night: midwinter on the CO2 cap of the south pole
./target/release/marsrover play --new --lon 0 --lat -90 --date 2025-05-30T10:33:00Z
# Polar night at Louth crater: its mound of water ice at midnight, the Sun 43 degrees down
./target/release/marsrover play --new --lon 103.2 --lat 70.5 --date 2026-04-25T19:52:00Z
# Polar day at Chasma Boreale: the Sun circles the canyon in the north polar cap all sol
./target/release/marsrover play --new --lon -47 --lat 84 --date 2025-05-29T23:01:00Z
# Polar day at Inca City: the Sun never sets over the ridges of the far south
./target/release/marsrover play --new --lon -63.6 --lat -81.3 --date 2026-04-25T03:50:00Z

# Louth crater at northern midsummer: the midnight sun, 7 degrees up at 01:40 local time, over the ice mound
./target/release/marsrover play --new --lon 103.2 --lat 70.5 --date 2025-05-29T23:01:00Z

# Inca City at the southern spring equinox (Ls 180): the season of the dark spiders on the ice
./target/release/marsrover play --new --lon -63.6 --lat -81.3 --date 2025-11-29T16:27:00Z
```

### The relay orbiters' moments

Each starts five minutes before its event as you see it (one light time after it happens on Mars), with a link at the place:
**O** looks through the orbiter (Shift+O back), **K** picks the rover or the other orbiter (C locks the camera on it, F follows
it), **G** looks the way the orbiter flies. They are in the dates list too (Shift+F7 / F8).

```bash
# MPO closest to Mars: 3350 km over Tharsis in full sun (the rover at the foot of the Olympus Mons scarp)
./target/release/marsrover play --new --lon -128.9 --lat 18.65 --date 2026-02-01T16:53:36Z

# MPO farthest from Mars: 23 580 km up over Valles Marineris, the whole lit disc in view (the rover in Ophir Chasma)
./target/release/marsrover play --new --lon -72.15 --lat -3.48 --date 2026-10-27T20:35:37Z

# MPO over the north cap: 63.4 N, the farthest north it flies (its orbit is inclined 63.4 degrees, so no pole), from Phoenix
./target/release/marsrover play --new --lon -125.75 --lat 68.22 --date 2026-11-17T07:15:58Z

# MPO over the south cap: 63.4 S, the spring frost and the pole in view, from the Mars Polar Lander region
./target/release/marsrover play --new --lon 165 --lat -76 --date 2025-12-20T13:25:11Z

# LMO right above the summit of Pavonis Mons, 393 km up, in the sun
./target/release/marsrover play --new --lon -113.06 --lat 0.02 --date 2026-06-01T19:17:53Z

# LMO over Opportunity's plains of Meridiani
./target/release/marsrover play --new --lon -5.5265 --lat -1.9462 --date 2026-06-01T11:23:02Z

# LMO and MPO closest to each other: 2957 km apart over the equator, each sees the other close up (from Gale)
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-06-30T23:29:18Z
```

### Dust storms and the seasons

```bash
# Gale crater in the global dust storm of 2018, less than a month after Opportunity fell silent
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2018-07-05T00:00:00Z

# The Viking 1 site in the great storm of 1977
./target/release/marsrover play --new --lon -47.9497 --lat 22.2697 --date 1977-06-13T04:40:00Z

# Spirit in the storm of 2007, when its sky was the darkest of the mission (tau 4.7) and the panels starved
./target/release/marsrover play --new --lon 175.527 --lat -14.6004 --date 2007-07-25T21:10:00Z

# Gale at aphelion (Ls 90), the clearest, coldest season
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2025-05-30T06:20:00Z

# Gale at perihelion (Ls 251), the season of the storms
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-03-26T09:30:00Z

# Jezero at northern spring (Ls 0)
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2024-11-12T05:50:00Z
```

### Link geometry: the closest approaches and the solar conjunctions

```bash
# Mars at its closest to Earth for almost 60 000 years (55.8 million km, 3 min 6 s one way); Earth is high in the sky
./target/release/marsrover play --new --lon -133.8 --lat 18.65 --date 2003-08-27T09:51:00Z

# The close approach of 2018, in the middle of the global storm (57.6 million km, 3 min 12 s)
./target/release/marsrover play --new --lon -121.42 --lat -8.84 --date 2018-07-31T07:49:00Z

# The close approach of 2020 (62.1 million km, 3 min 27 s)
./target/release/marsrover play --new --lon -104.6 --lat 11.74 --date 2020-10-06T14:18:00Z

# Solar conjunction of 2021: the Sun is in the way, no link, 22 minutes one way; Sun and Earth stand together near the
# zenith
./target/release/marsrover play --new --lon -47.9497 --lat 22.2697 --date 2021-10-08T05:25:00Z

# Solar conjunction of 2023: the same, with the Sun high over Gusev
./target/release/marsrover play --new --lon 175.4729 --lat -14.5684 --date 2023-11-18T05:45:00Z

# Solar conjunction of 2026, 20 minutes one way
./target/release/marsrover play --new --lon 84.86 --lat 12.58 --date 2026-01-09T10:07:00Z
```

### Starry nights, and Earth as an evening star

```bash
# Gale at night, with a link through the polar relay
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-01-01T18:30:00Z

# A night on the summit of Olympus Mons: the clearest stars of the planet
./target/release/marsrover play --new --lon -133.42 --lat 17.36 --date 2026-02-22T13:20:00Z

# A night on the floor of Hellas, under the thickest air
./target/release/marsrover play --new --lon 62.14 --lat -32.8 --date 2026-03-01T05:20:00Z

# A night in Jezero
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2026-05-24T09:30:00Z

# A night on Meridiani Planum
./target/release/marsrover play --new --lon -5.5265 --lat -1.9462 --date 2026-05-02T02:20:00Z

# A night at the bottom of Valles Marineris, a strip of sky between the walls
./target/release/marsrover play --new --lon -73 --lat -10.3 --date 2026-06-01T02:30:00Z

# Earth as the evening star over Jezero: 28 degrees up, the Sun 12 degrees below the horizon
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2026-11-05T19:50:00Z

# Earth as the morning star over Gale
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2025-04-24T01:20:00Z

# Earth as the evening star over the summit of Olympus Mons
./target/release/marsrover play --new --lon -133.42 --lat 17.36 --date 2026-11-17T17:30:00Z
```

### The sky bodies through the telescope

At the highest zoom (the wheel or `-` down to 0.01 degree, or E and a typed field of view) the bodies of the sky are lit globes with a face. K
points the camera at the next body above the horizon and follows it (the overlay says `FOLLOWING ...`), the keys 3, 4 and 5 show it in the near
infrared, the thermal camera (temperatures; the Earth's are measured) and the ultraviolet. The elevations below were read from the game.

```bash
# Saturn 56 degrees up with its rings and Titan beside it, Phobos 19 degrees up in the east (magnitude -5.2, the crater Stickney), Uranus and Neptune
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-01-01T18:30:00Z

# Jupiter 37 degrees up with Io, Europa, Ganymede and Callisto, Saturn 43 degrees, a full Phobos 22 degrees: the evening of Mars' opposition
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2020-10-15T13:00:00Z

# Earth and its Moon 26 degrees up in the twilight over Jezero, Venus 14 degrees up beside them
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2026-11-05T19:50:00Z

# Earth and the Moon 16 degrees up before the dawn over Gale, Phobos and Deimos on the two horizons
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2021-03-10T19:00:00Z

# The Sun, 47 degrees up over Gale: photographed through the equivalent of a solar filter, a grey disc with its limb darkening in a black sky
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-08-25T13:35:00Z
```

### Levels, slopes and the parameter switch

`--radio-level` (0 an ideal link .. 2 a rescue mode), `--random-level` (0 .. 2) and `--max-slope` (4 .. 60 degrees) are chosen
once for a game; with `--allow-params-edit` the SETTINGS page (F8) can change them while you play.

```bash
# Learn the controls: an ideal radio link (0) and a world without any randomness (0)
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-12-05T06:20:00Z --radio-level 0 \
    --random-level 0

# The default game spelled out: radio level 1, random level 1, climbs up to 14 degrees
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-12-05T06:20:00Z --radio-level 1 \
    --random-level 1 --max-slope 14

# A hard game in the canyons: a noisy link, a wild world and a rover that climbs only 6 degrees
./target/release/marsrover play --new --lon -73 --lat -10.3 --date 2025-07-07T21:00:00Z --radio-level 1.5 \
    --random-level 1.8 --max-slope 6

# The worst of everything on the floor of Hellas: a rescue-mode link (2), the wildest world (2), the weakest climber
# (4)
./target/release/marsrover play --new --lon 62.14 --lat -32.8 --date 2025-10-11T00:50:00Z --radio-level 2 \
    --random-level 2 --max-slope 4

# An extreme climber (60 degrees) on the flank of Arsia Mons
./target/release/marsrover play --new --lon -120.1 --lat -8.35 --date 2024-12-12T14:20:00Z --max-slope 60

# The tuner's game: random level, radio level and max slope can be changed in the settings page (F8) while you play
./target/release/marsrover play --new --lon 77.4509 --lat 18.4447 --date 2026-12-18T17:40:00Z --allow-params-edit \
    --random-level 0.755 --radio-level 0.5 --max-slope 30

# A game you can repeat: the same seed gives the same weather, rocks and glitches
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2026-12-05T06:20:00Z --seed 20261222

# The great storm of 1971 for the brave: Olympus Mons, a rescue-mode link, a wild world, a rover that can be tuned
./target/release/marsrover play --new --lon -133.42 --lat 17.36 --date 1971-11-16T23:50:00Z --radio-level 1.8 \
    --random-level 1.5 --max-slope 20 --allow-params-edit

# A deterministic polar night: radio level 0.2 and random level 0 at the north pole in midwinter
./target/release/marsrover play --new --lon 0 --lat 90 --date 2026-04-25T03:50:00Z --radio-level 0.2 --random-level 0
```

### Random starts and the best moment

```bash
# Anywhere, any time since 1970
./target/release/marsrover play --new --lon random --lat random --date random

# Anywhere, at a moment with a working link and an afternoon sun
./target/release/marsrover play --new --lon random --lat random --date best

# A random start that is the same every time you type the line
./target/release/marsrover play --new --lon random --lat random --date random --seed 2026

# Gale, at the best moment of the past year
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best

# Gale on a random day since 1970
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date random

# Somewhere on the equator, at the best moment
./target/release/marsrover play --new --lon random --lat 0 --date best

# A random place on the 80th parallel north
./target/release/marsrover play --new --lon random --lat 80 --date best
```

### Coordinates in other spellings

```bash
# Gale in degrees, minutes and seconds
./target/release/marsrover play --new --lon 137d26m30sE --lat 4d35m22sS --date best

# The summit of Olympus Mons in degrees, minutes and seconds, west and north
./target/release/marsrover play --new --lon 133d25m12sW --lat 17d21m36sN --date best

# East longitudes may run to 360: this is Eagle crater, 5.53 W (Opportunity's landing site)
./target/release/marsrover play --new --lon 354.4734 --lat -1.9462 --date best

# A negative value can also be written with an equals sign
./target/release/marsrover play --new --lon=-133.42 --lat=17.36 --date best

# Gusev crater (Spirit's landing site) in degrees, minutes and seconds, east and south
./target/release/marsrover play --new --lon 175d28m22sE --lat 14d34m06sS --date best
```

### Window, picture and folders

```bash
# A 1024x768 window with the high camera setting
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --size 1024x768 --resolution high

# Full screen (F11 toggles it while playing)
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --fullscreen --resolution high

# No OpenGL (a remote desktop, a virtual machine) and a small picture
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --software --size 640x480 \
    --resolution low

# Silent: the sound system is never opened
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --no-sound

# Data and saves in folders of your own
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --data ./data --saves ./my-saves

# Leave after 600 frames (ten seconds) and keep the last picture
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date best --frames 600 --screenshot gale.png
```

### Everything at once

```bash
# A winter night at 86 N for a rover that can be tuned, with the high camera setting
./target/release/marsrover play --new --lon 45 --lat 86 --date 2026-01-29T15:40:00Z --seed 86 --random-level 1.2 \
    --radio-level 0.8 --max-slope 12 --allow-params-edit --resolution high --size 1024x768

# The 2018 storm at Gale on a hard, repeatable setting
./target/release/marsrover play --new --lon 137.4417 --lat -4.5895 --date 2018-07-05T00:00:00Z --seed 2018 \
    --random-level 1.4 --radio-level 1.3 --max-slope 8
```

### Pictures without a window

```bash
# The horizon from the top of Olympus Mons, with the sky bodies named
./target/release/marsrover screenshot --out shots/olympus-summit.png --lon -133.42 --lat 17.36 \
    --date 2026-06-01T23:50:00Z --el 5 --fov 100 --labels

# The sky of the polar night at the north pole (the zenith is el 90)
./target/release/marsrover screenshot --out shots/north-pole-night.png --lon 0 --lat 90 --date 2026-04-25T03:50:00Z \
    --el 40 --fov 140 --labels

# The map page (F3) over the floor of Hellas, 600 km across, in the elevation layer
./target/release/marsrover screenshot --out shots/hellas-map.png --page 3 --map-layer 4 --map-km 600 --lon 62.14 \
    --lat -32.8 --date 2025-10-11T00:50:00Z

# Gale in the multispectrum camera (mode 8), in the 2018 storm
./target/release/marsrover screenshot --out shots/gale-multispectrum.png --mode 8 --lon 137.4417 --lat -4.5895 \
    --date 2018-07-05T00:00:00Z

# Valles Marineris in the 3D elevation camera (mode 10)
./target/release/marsrover screenshot --out shots/valles-3d.png --mode 10 --az 90 --fov 120 --lon -73 --lat -10.3 \
    --date 2025-07-07T21:00:00Z
```

## Controls

| Where | Keys |
|---|---|
| everywhere | F1 camera, F2 sensors, F3 map, F4 charts, F5 commands, F6 system, F7 objects, F8 settings; Esc menu (R resume, S save, L load, H help, N new game, M main menu, Q save and quit, X X quit without saving); P pause; **R recover (the panic key; in the pause menu R resumes)**; F9 quick save; F10 help; F11 full screen; F12 screenshot (`shots/`); `,` quieter, `.` louder, `/` mute; **Shift makes the step of any number a big one, Ctrl a tiny one; E types the number of the page** (camera aim, map scale, chart window, speed limit). The top bar has buttons for MENU, PAUSE, the volume and SHOT; a red R RECOVER button shows above the message line when a slope has stopped the rover |
| camera | arrows turn, + / - or wheel zoom (one arc second to 180 degrees: 3 % a press, Shift 15 %, Ctrl 0.6 %), drag with the mouse, Tab or 1..9 and 0 pick the picture (11 of them: visible, night, near infrared, thermal, ultraviolet, radar, lidar, multispectrum, thermal triple, 3D elevation, 3D slope; 0 goes from one 3D view to the other), E types the azimuth, elevation and field of view, H home, N north, B back, U look at the zenith, Shift+U look down (an orbiter's nadir), K / Shift+K point at the next / previous sky body (the other vehicles first, with their distances, then the Sun, moons, planets, Earth) and follow it as the sky turns until a key, a drag or an aim moves the camera (zooming does not), C lock what is under the cross (a place, a body, the stars) as the target and follow it, F stop / start following the target, G forward view on / off (the camera looks the way the vehicle goes, azimuth and elevation: the rover along its heading and the slope under it, an orbiter along its velocity over the ground, and turns with it; arrows or a drag turn it off to a side or up and down and it keeps that; C, F, K and A end it), L name the sky bodies, A auto camera on / off on the rover and the orbiters (it looks around by itself; a key, a drag or the wheel holds it for 20 s), W add a waypoint ahead, D distance ahead, Enter send, S stop, T reductor on / off |
| map | click adds a waypoint, drag or arrows pan (a cross marks the middle of a moved map: W adds a waypoint there), wheel or + / - zoom (from the whole planet to 30 m across), E types the scale, right click removes, 1..5 layers, G global, C follow the rover, Backspace undo, Delete clear |
| commands | Enter send the plan, V send a speed limit, [ and ] change it (E types it), S stop, X cancel the selected command, T reductor on / off (with one waypoint planned it sends the drive too), R recover, ; and ' the height of the camera mast (Shift+E types it), M send it |
| sensors | Up/Down pick a reading, U change its unit (on the camera FOV: deg min sec / decimal degrees), S metric/imperial/SI, C coordinate style |
| charts | Up/Down pick a channel, 1..7 window, + / - stretch or shrink it, Left/Right scroll (Shift faster, Ctrl slower), Home oldest, End live, **E types the length of the window (minutes, 0 for all the history) and how far back it ends (days before the newest sample, decimals for hours: 0.5 is 12 hours; 0 is the newest)**, U change the unit, L log scale on / off (readings that are never negative) |
| objects | Up/Down, G drive next to it, M show on the map, C look at it |
| settings | Up/Down pick a row, Left/Right, a click or Enter change it (Shift: big steps, Ctrl: tiny ones; E or the TYPE button types a number): unit system, coordinates, old-TV effect, random level, radio level and max slope (all three locked unless the game was started with `--allow-params-edit`), Atmosphere in the views and Useful view time for detail (both require `--allow-params-edit`), scan lines, camera resolution, volume, sound, window size, full screen, Save game and Load game (Enter opens the slot list), then every display unit |
| new game | Tab / Up / Down pick a field (the last, AUTOSAVE, beside the random seed: minutes between two autosaves, 0 for none or 10 and more), F2 random place, F3 random date, F4 best date, F5 / F6 randomness, **F1 / F12 radio level**, F9 / F10 max slope (Shift: big steps, Ctrl: tiny ones), F7 / F8 or PageUp / PageDown the 89 places (the wheel scrolls the list, a click picks), **Shift+F7 / F8 or Shift+PageUp / PageDown the 42 dates** (landing days with their places, dust storms, the strongest solar particle events, closest approaches, solar conjunctions, seasons, polar nights and polar days with a link, and moments of the relay orbiters five minutes before they happen), Enter starts |

## Saving and loading

A save holds the whole simulation: where the rover is, its heading, health, odometer and RTG level, both clocks, the commands in
flight and in the queue (the gear and recover commands included), the whole sensor history behind the charts (of the rover and of both orbiters, every sample however long the game), the driven track, the whole message log, the
max slope and the gear (the reductor) of the rover, the radio level, and the seed and randomness level
(terrain and weather are rebuilt from those). Loading brings back exactly the saved moment; nothing happens to the rover while the
game is not running. The camera direction, zoom and mode, the map view and the selections on the pages are not saved and start at their
defaults. Loading replaces the game that is running, so
save it first if you want to keep it.

| To | Do |
|---|---|
| Quick save | **F9** saves the current state in the background. It writes into the slot of 1 to 20 this game was last saved to or loaded from, or, in a new game (or one loaded from its autosave), into the first free one (and keeps using that one), so one game never overwrites another. Wait for "quick saved to slot N" to confirm the write. Repeated presses while saving keep the latest pending state. |
| Save into a slot you choose | **Esc** (the pause menu; the game pauses), then **S**. Pick a slot with Up/Down, PgUp/PgDn, Home/End or a click, and press **Enter** (button ENTER SAVE HERE); a game already in that slot is replaced. **N** saves into the first free slot, **D** twice deletes the selected slot, **Esc** goes back |
| Load | **Esc**, then **L** (in the main menu: L LOAD A SAVED GAME, or C CONTINUE for the newest save). The list has the autosave of every game first (`auto` in cyan, the newest at the top), then the slots 1 to 20; it scrolls with Up/Down, PgUp/PgDn and Home/End, opens on the newest save, and under it names the whole game of the selected one. Press **Enter**: a "PREPARING THE ROVER" screen reads the maps, then the game goes on from the saved moment |
| Save or load from the settings | **F8**, the **Save game** and **Load game** rows: **Enter** (or a click, Space) opens the same slot list as above |
| Autosave | every game has its own, named after where and when it started and when you started it: `<place>, <moment>, started <YYYY-MM-DD HH:MM:SS.S> UTC`, for example `Gale crater, Curiosity lands, started 2026-12-24 11:25:03.4 UTC` (the place is the name from the list, or the coordinates; the moment is the name from the dates list, or the date). It is written when the program ends (closing the window, or **Esc**, **Q** SAVE AND QUIT) and, when asked for, every N minutes of play: `--autosave N` or the AUTOSAVE field of the new game form, N 10 or more (0, the default, for none; the value stays for the rest of the run, for loaded games too). That one is written in the background while the game goes on (the game is taken in a moment, then compressed and written on another thread; only a failure says something), not while paused, in a blackout, or after the rover is lost; a save that ends the game waits for it first. It never goes into another game's: start a new game, save and quit, and the first game's autosave is still there. A game loaded from its autosave or from one of its saves in the slots goes on with that same autosave (every save carries the name of its game). There is no limit: every game keeps its own, and none is ever overwritten by another. The single autosave of older versions (slot 0) is listed and loads, and is never written again. By hand only slots 1 to 20 can be written |
| Quit without saving | **Esc**, then **X** QUIT WITHOUT SAVING, and **X** again to confirm (any other key calls it off): the program ends and writes no autosave; the saves on disk stay as they were |
| See or delete the saves from the shell | `make saves` (or `marsrover saves`) lists them; `make clean-saves` (`marsrover saves --delete-all`) deletes every saved game, the autosaves and the slots; `saves/prefs.txt`, the preferences, stays. `ARGS="--saves DIR"` for another folder. A single save: **D** twice in the list |

A quick test: press F9, let the game run (or turn the camera, or send a command), then Esc, **L**, Enter: the clocks and the rover are back
at the moment of the save.

The saves are folders `saves/slotN/`, N from 1 to 20 for the slots and from 101 up for the autosaves of the games (one for each game) (`meta.txt`
is a readable summary with the name of the game, `state.bin` the checksummed state, compressed with zstd, `seg-<hash>.bin` the
blocks of the history), and `saves/prefs.txt` keeps
the units, picture, sound and window settings, the log scales of the charts and the randomness, radio level and max slope that the New game form
starts with (the ones of the last game). Saves of an older version
load as they were made: a game saved before the max slope existed has the default 14 degrees and the normal gear, and one saved before the radio level was
kept (saves of version 4 and older) leaves the radio level of the run as it is. `--saves DIR` or `MARS_SAVES` choose another folder; `saves/` is not part of the git history.

**Long games.** A game of many months keeps every sample (one every 10 s per vehicle: 3.7 million a vehicle in fourteen
months, about 650 MB each in memory). What no longer changes, the samples that reached Earth more than a day ago, goes in
blocks of 65,536 samples (about 7.6 days), each a file `seg-<hash>.bin` named after its content, written once, compressed
(zstd, column by column, every channel including the gravimeter), and checked when it is read back. A save writes only the
blocks that are new and the rest of the game into `state.bin`, so the second save of a fourteen-month game writes a few
megabytes, not gigabytes; a save into another slot links to the blocks a slot holds already instead of copying them; the
blocks no save of the slot needs any more are removed, and deleting a slot removes its blocks. Loading reads the blocks on
all the cores. Measured with fourteen months of the rover and both orbiters (11 million samples, 1.9 GB as numbers): the first
save takes the game in 0.8 s and writes 668 MB in about 40 s (in the background for an autosave), the next one takes it in a
millisecond and writes 5 MB in 2 s, and loading takes 2 s, the game running again 0.3 s later. zstd rather than xz: about as
small on these numbers, and many times faster to write, which matters for an autosave of gigabytes. Saves of version 10 and
older (one `state.bin`, not compressed) load as they were.

## Data

Everything the game needs is read from `./data` (or the folder of `$MARS_DATA` / `--data DIR`), so it plays fully offline
once the data is there. **The repository holds only code, documentation and tools (about 450 KB): `data/` is listed in
`.gitignore` together with `target/`, `saves/` and `shots/`, so none of the downloaded files is ever part of the git
history.** A fresh clone has no data (the game says so and points to `make data`); one command fetches it:

```bash
git clone <this repository> mars && cd mars
make data       # everything, see below: about 213 GB to download, about 50 GB kept; resumable: run it again after an interruption
make run
```

`make data` is the one command for a fresh clone, and the same command fills in whatever is missing later: after the files of the
table below (about 67 GB to download, about 26 GB kept as JPEG XL) it makes again the quarter-size copy of the 64k Milky Way when an
earlier version made it without naming its set (`marsrover convert-data`, from the set), then the maps of the bodies that are missing,
incomplete or out of date (`tools/make_bodies.py --repair`: `bodies.json` stamps every body whose maps are all made with the recipe they
were made by, so only the bodies without a stamp, with another recipe, without the finer copies or the copies at the full size of the
data that are wanted, or with a map or copy that is gone are made again, from the pictures kept in `data/bodies`; all of them, about 30 minutes, the first time after a
converter without stamps; it needs Python 3 with numpy, OpenCV, Pillow and SciPy), downloads the 5 m tiles of the 89
places of the New game list that are not here yet (`marsrover ctx-fetch all-places`: 81 tiles, about 1.8 GB each to download and
0.3 GB each kept, a few hours in all) and ends with what `marsrover check-data --all` says (`state: complete` when all is there;
`make data` fails otherwise). Then every place of the list starts at once. A map of a body that the running game could not read
is read again once its file changes. With words (`ARGS="dem sky"`), `--list` or `--no-convert` it only does the files.

### Checking and repairing an older data folder

Run **`make ensure-data`** with the game and other data tools closed. Use `make ensure-data ARGS="--data /path/to/data"`
for another folder. Run the same command again after an interruption. Keep a backup of your data and local manifest.

* The command checks all official source entries against the last local manifest records and refreshes the small site and
  traverse catalogues. It decodes the retained JPEG XL sets and records the index and content digests in `verified.json`.
  Unchanged sets are checked by SHA-256 on later runs. With `jxlinfo` it also checks bit depth and channels.
  An old installation without a digest gains a local baseline.
  This cannot prove a deleted original's historical contents or detect every upstream change.
* It checks both star caches against the catalogue revision, verifies survey tiles including finer orders from play, checks the global map pyramid and
  rebuilds missing or stale body maps. New CTX conversions and the first check of an older tile decode the
  5 m chunks, 20 m copies and overview. Each tile gets a `checksums.json` file. Later runs read every chunk and
  check its CRC32 group. A damaged native image is rebuilt from the complete ZIP if available, or downloaded again.
  Damaged copies and overviews can be rebuilt from the native chunks. Use `make data-validation` to force another full decode.
  The CTX list includes every preset, every installed tile and extra names retained by previous checks.
  To include areas explored on another machine, use e.g. `make ensure-data ARGS="--ctx E016_N84 E-032_N-04"`.
  The names are saved before transfer, so a plain `make ensure-data` will include them on later runs.
* Replaced downloads and CTX folders are kept under `_work/replaced-*`. Inspect those backups before removing them.
  A nonzero exit means a check or repair failed. The individual commands below help diagnose it.


For read-only checks, set
`MARS_DATA` to the same folder for every step if you keep data elsewhere.

```sh
make release
game=./target/release/marsrover
d=${MARS_DATA:-./data}
python3 tools/fetch_data.py --list
python3 tools/fetch_data.py --audit
"$game" check-data --all --verify
"$game" sky-fetch --verify --jobs 4
```

* `--list` shows the expected sources and URLs. The offline audit compares unconverted files with their local SHA-256
  records. For a converted source it checks the index hash when recorded and each tile's size. Older installations can
  lack a digest for the retained representation. The audit reports that separately. A lossy image cannot reproduce
  the deleted original's checksum. These checks cannot detect a new upstream revision at the same URL.
* `make data-validation` runs the CTX and readiness check above. It checks all required body bands and tiers, the basic sky surveys
  and the preset places. It decodes every native chunk, overview and available 20 m chunk of **every installed CTX
  tile**, including those outside the presets. It can take a long time. Other sets are checked structurally and sky
  survey files for presence. A successful check alone cannot establish that every retained pixel is correct.
* `sky-fetch --verify` decodes the installed survey tiles, including the finer orders visited during play, and reports
  interrupted transfers. A `.none` marker records a location with no coverage. Run `"$game" sky-fetch --repair --jobs 4`
  to download missing or damaged survey tiles. Repeat the offline check afterward.
* For a normal upgrade run `make data`, then repeat the checks. This fills missing downloads, updates sky quarter
  copies, prepares the global maps, repairs body maps and adds missing CTX quarter copies. Complete retained JPEG XL
  sets work without the original images. To rebuild just the derived body maps use `make bodies ARGS="--repair"`.
  For a forced rebuild of one body use e.g. `make bodies ARGS="titan"`.
* To repair **only a CTX quarter level**, move that tile's `m4.json` into a backup directory outside the data folder.
  Run `"$game" ctx-fetch all-places`. It regenerates absent quarter levels from native chunks across the entire
  installation. If the **native chunks or overview** fail verification, move the affected tile directory to a safe
  location and fetch its exact name, even for a non-preset tile. Keep the backup until verification passes.

```sh
# Example for one damaged CTX tile. Substitute the name printed by verification.
tile=E136_N-08
backup=$(mktemp -d "$d/../mars-backup.XXXXXX") &&
    mv "$d/ctx/$tile" "$backup/" &&
    "$game" ctx-fetch "$tile" &&
    "$game" check-data --all --verify
```

* For a corrupt source or an intentional refresh, move the affected original and its corresponding `.jxlset`, if
  present, outside the data folder. Fetch just the source using its path from `--list`, for example
  `python3 tools/fetch_data.py imagery/Mars_Viking`. Run `make data` to update dependent products, then repeat validation.
  To force a global cache rebuild use `"$game" prepare-overview --rebuild`. Keep backups until the game reads the new files.

`make data` runs `tools/fetch_data.py`. It knows where every file comes from (the table below), puts it into the right
subfolder of the data folder (`spice/`, `sky/`, `dem/`, `imagery/`, `objects/`, `bodies/`), fetches the big files in several parallel
ranges (the USGS host gives about 1 MB/s per connection; the 63 GB of the core set took a little over 3 hours on the machine this was
written on), skips what is already complete (its size equals the size the server reports, or it is already stored as JPEG XL, see below), resumes what is partial, and records the
time, size, SHA-256 and URL of every file in `data/MANIFEST.tsv`. A file whose size the server does not report comes in ranges all the same when
the answer to a request for its first byte tells the size, and otherwise over one connection (begun again, not resumed, after an interruption): it is
kept only when the transfer ended where the answer itself marks its end, and once it is there it counts as complete. After each download it stores a raster image as JPEG XL
(`marsrover convert-data`) and deletes the original once the replacement is proven, so the disk only ever holds the biggest original on top of what is already converted. Options go through `ARGS`:

| Command | Does |
|---|---|
| `make data ARGS="--list"` | shows every file, its source and whether it is already there (as the file or as JPEG XL); downloads nothing |
| `make data ARGS="--data /big/disk/mars-data"` or `MARS_DATA=/big/disk/mars-data make data` | puts the data in another folder (play with `--data DIR` or `MARS_DATA` set the same way) |
| `make data ARGS="dem sky"` | only the files whose path contains one of these words |
| `make data ARGS="--conns 4"` | connections per big file (default 12) |
| `make data ARGS="--no-convert"` | downloads only; the images stay as they came, until `make convert` |
| `make convert` | `marsrover convert-data` on the data folder: stores every raster image as JPEG XL, proves it, deletes the original; `make convert ARGS="--list"` only says what it would do |
| `make bodies` | makes the maps of the Sun, the planets and the larger moons (`data/bodies/maps`, 117 maps, 50 finer copies and 64 native copies, listed by band in `tools/body_maps.json`) from the pictures that `make data` fetched into `data/bodies`; `make bodies ARGS="earth jupiter"` only those, `ARGS="--no-fine"` without the finer copies (making the copies of the Earth takes about 25 GB of memory), `ARGS="--no-native"` without the native copies. It needs Python 3 with numpy, OpenCV, Pillow and SciPy, and for the pictures still in their downloaded form (GeoTIFF; Akatsuki's NetCDF files of Venus always) the GDAL command-line tools `gdal_translate` and `gdalinfo` with NetCDF support (`gdal-bin` on Debian/Ubuntu, `gdal` on FreeBSD, Fedora and Homebrew; it says so before it makes anything); it is optional: without the maps the bodies stay discs without a face |

The game makes the rest of `data/` itself: `ctx/` (the 5 m tiles as lossy JPEG XL: those of the places of the New game list by
`make data`, the others on demand, see below),
`overview/` (the global map cache), `_work/` (scratch files of downloads and conversions) and the star caches in `sky/`.

`marsrover check-data` (or `make check-data`) says which of this is on the computer, in three groups: **required**, without which
the game cannot start (`de440s`, `mar099s` and the elevation model); **optional**, each with what the game does without it (no colour
from orbit, no infrared map, a plain night sky ...); and the **tools** `cjxl` / `djxl` and `curl`, followed by the 5 m CTX tiles that are already
here and the state of the global map cache. The last line is the state: `complete`, `the game starts` (what is missing is listed
above, with the gigabytes `make data` still has to fetch) or `the game cannot start`. The exit code is 0 when the game can start, 1 when it
cannot and 2 for an unknown option; `--all` also wants every optional file and both tools (exit 1 otherwise), the gate that `make test-real-data` begins with.
For `--all`, `bodies.json` must list a visible, near infrared and ultraviolet map of every body, and every map and finer copy it
names must be there (as the PNG file or its whole JPEG XL set); every sky survey tile that comes with the data (20,592) must be there
as its picture or as the mark that its survey has no data there (`Npix<n>.none`, from the server's answer). What is missing is named.
It honours `--data DIR` and `MARS_DATA` like the game. A place whose 5 m tile is not here is played with the 232 m colour map, and
with `MARS_OFFLINE=1` it is never fetched.

What `make data` downloads, about 72 GB (66 GB the core set, which the rows down to the human hardware add up to, 4 GB for the sky bodies at the
highest zoom and 1.9 GB of sky survey tiles, which the game can do without), and what is kept of it (see the next section):

| Data | Download | Kept as | Use | Source and credit |
|---|---|---|---|---|
| HRSC+MOLA blended elevation, 200 m | 11.4 GB | lossless JPEG XL, 1.3 GB | 3D terrain, slopes, elevation maps | USGS Astrogeology Science Center; NASA MOLA, ESA/DLR/FU Berlin HRSC |
| Viking MDIM 2.1 colour mosaic, 232 m | 12.7 GB | lossy JPEG XL, 1.2 GB | colour of the ground | USGS Astrogeology Science Center, NASA/JPL |
| THEMIS infrared day and night, 100 m | 22.8 GB + 15.2 GB | lossless JPEG XL, 11.3 GB + 10.5 GB | infrared and thermal inertia | Arizona State University THEMIS team, USGS, NASA |
| NAIF SPICE: `de440s`, `mar099s`, leap seconds, constants | 0.1 GB | as it is (kernels) | positions of the planets, Phobos and Deimos, Earth | NASA/JPL NAIF |
| AT-HYG v4.0 star catalogue | 0.2 GB | as it is (catalogue) | stars | astronexus/athyg (CC BY-SA 4.0), from Hipparcos, Yale BSC, Gliese |
| Milky Way 2020, 16k | 0.4 GB | lossy JPEG XL, 38 MB | the Milky Way | NASA Scientific Visualization Studio, Gaia (ESA/DPAC), Hipparcos/Tycho |
| Milky Way 2020, 64k in galactic coordinates | 3.2 GB | lossy JPEG XL, 1.2 GB: every pixel of the 65536 x 32768 picture, in 1024 tiles of 2048 x 1024; and a quarter-size copy of 94 MB (16384 x 8192) made from it for the wider views | the Milky Way zoomed in (the copy from 316" to 79" a pixel, the whole picture from 79" to 19.8") | NASA Scientific Visualization Studio, Gaia (ESA/DPAC), Hipparcos/Tycho |
| Human hardware on Mars and the real rover traverses | 4 MB | as it is (tables) | objects | azmth.space (CC BY 4.0), from NASA/JPL, HiRISE, NSSDCA, ESA, CNSA |
| NAIF SPICE: `jup365`, `sat441` (the moons of Jupiter and of Saturn) | 1.8 GB | as it is (kernels) | Io, Europa, Ganymede, Callisto and Titan in the sky | NASA/JPL NAIF |
| Pictures of the Sun, the planets and their larger moons (about 65 files, see below; the four VIIRS layers of the Earth also in 16 quarters of 8192 x 4096 for its finer maps, 0.2 GB) | 2.7 GB | JPEG XL sets, 3.3 GB with the maps made from them (`bodies/maps`, 1.21 GB, the finer copies and the copies at the full size 1.02 GB of it) | the faces of the bodies at the highest zoom, in the bands of the cameras | NASA, USGS Astrogeology, STScI/MAST, ESA, see [License](#license) |
| Sky surveys to HiPS order 4 (2MASS, GALEX, AllWISE W3; Haslam 408 MHz to order 2; NVSS and SUMSS from order 2), `marsrover sky-fetch` | 1.9 GB, 20,592 tiles (17,040 of them, the other 3,552 outside a survey) | JPEG XL, lossless from the JPEG and PNG tiles | the near infrared, ultraviolet, thermal and radio sky | CDS HiPS, see [License](#license) |
| Finer sky survey tiles (DSS2 to order 9, Pan-STARRS to 11, the others to 6 to 9) | on demand | JPEG XL, lossless from the tiles | the sky zoomed in, down to 0.2" a pixel | CDS HiPS, see [License](#license) |
| Global CTX mosaic V01, 5 m | on demand | lossy JPEG XL chunks, about 300 MB a tile (140 to 580): every 5 m pixel, with a quarter-size copy (20 m) and the 1/16 overview (80 m) for the views whose pixels are coarser | detail from orbit and from the orbiters' close looks | Caltech Murray Lab; images by MRO CTX, Malin Space Science Systems, NASA/JPL; Earth and Space Science, doi:10.1029/2024EA003555 |

The THEMIS night mosaic only reaches 60 degrees of latitude: further out the night infrared map shows no data and the
ground gets no thermal correction from it. The licence of every data set is listed under [License](#license) at the end.

**The faces of the bodies** (`data/bodies`, made into maps by `make bodies`) are what the cameras paint on the Sun, the planets and the
larger moons at the highest zoom. A map is an 8 bit picture, the longitude growing to the right from -180 to 180 degrees east and the north up; its
reflectance is `rmax * (v / 255)^2.2`, the maps of the Sun are a pattern with a mean of 1, and `bodies/maps/bodies.json` says for every body and band
where the map is, its mean, the Minnaert exponent that darkens the limb of a body with an atmosphere, and whether the map is measured or derived. **Derived** means made from a
measured band with an assumed factor (a body that has no picture in a band of the camera gets one that looks like it), and is no measurement:

| Body | Visible | Near infrared | Ultraviolet | Thermal camera |
|---|---|---|---|---|
| Sun | SDO/HMI continuum (the limb darkening is put back by the game) | the same, derived | SDO/AIA 1700 A | 5772 K, limb darkening |
| Mercury | MESSENGER MDIS colour mosaic, desaturated | MDIS 996 nm | derived from the 433 nm band | estimate |
| Venus | derived: the cream of the cloud tops with the ultraviolet pattern, faint | derived, fainter | Akatsuki UVI 365 nm, seven views of 2016 and 2017 joined round the planet (Pioneer Venus Orbiter without them) | **measured**: Akatsuki LIR cloud-top temperatures |
| Earth | Suomi NPP VIIRS true colour, 21 June 2021 (NASA GIBS), the Blue Marble where it is dark | VIIRS 0.865 um (oceans black) | derived: clouds and ice bright, the ground not seen | **measured**: VIIRS band I5 (11.45 um) brightness temperature, by day and by night |
| Moon | LRO WAC colour map | LROC 643 nm times the LOLA 1064 nm albedo | derived from the blue | estimate (radar: LRO Mini-RF S band, measured) |
| Phobos, Deimos | Viking mosaics (USGS/DLR, NASA 3D Resources), a reddish tint added | derived | derived | estimate |
| Jupiter, Saturn, Uranus, Neptune | Hubble WFC3/UVIS OPAL global maps in three filters, calibrated to I/F | the red and the methane filters | the 343 nm filter (Jupiter, Saturn), derived from the blue filter (Uranus, Neptune) | estimate (cloud tops) |
| Io, Europa, Ganymede, Callisto | Voyager and Galileo mosaics (USGS) | derived | derived | estimate |
| Titan | derived: the orange haze | Cassini ISS 938 nm, the ground that shows through the haze | derived: the haze absorbs it | estimate |

The thermal camera shows measured temperatures only for the Earth; the other bodies are the equilibrium of the sunlight on a dark surface or the temperature of the cloud
tops, which is an estimate. The pictures are one day or one mosaic (the spots of the Sun are those of the day the picture was fetched, the Earth's clouds those of 21 June 2021). A body is a disc of its
mean colour until its map is loaded (a moment after the start), and without the maps (no `bodies/maps/bodies.json`) the bodies stay what they were: points of light and plain discs. The moons of Jupiter and Saturn need their kernels (`spice/jup365.bsp`, `spice/sat441.bsp`); without them they are not in the sky.

**Every raster image is stored as JPEG XL.** A raster image (GeoTIFF, PNG, JPEG, FITS, OpenEXR) is kept as a JPEG XL *set*, a folder
`NAME.jxlset/` next to where the file was, and the original is deleted once the set is proven. What is stored how depends on what the
game does with the values, not on the file type:

| Kind of image | Stored as | Why |
|---|---|---|
| elevation model, THEMIS infrared day and night (thermal inertia and ground temperature are computed from them), Moon albedo (16-bit), the Earth brightness-temperature maps and the thermal maps made from them, and any raster the converter does not know | **lossless**: every sample comes back exactly (16-bit values, no-data and georeferencing kept, nothing is scaled or converted first) | measurements that the simulation computes with |
| colour mosaic, the maps and mosaics of the Moon, planets and moons, the Milky Way, the 5 m CTX imagery | **lossy**, with a distance chosen for the use (0.3 for the sky, 0.5 for the colour mosaic, 0.8 for the maps of the bodies, 1.5 for the 5 m tiles) | pictures; what the conversion changed is measured and recorded (the colour mosaic: a mean error of 0.96 on a scale of 255) |
| JPEG pictures | the JPEG file is **transcoded** losslessly and comes back byte for byte | they are lossy already |
| FITS images (the planet images of the Hubble OPAL programme, 32-bit floating point) | **lossless**: the file is rebuilt byte for byte, its header is kept in the set | calibrated measurements |
| kernels, catalogues, object tables, saved games, caches | unchanged | they are no images |

A raster too big to be converted in memory is cut into 2 x 2 parts (north-west, north-east, south-west, south-east) again and
again, in a regular grid, until every part fits: the estimated memory of encoding and decoding it, with the other workers running at
the same time, stays within 32 GB (`--budget-gb`), and a decoded part is at most 32 MiB because the game decodes whole parts
(the elevation model is 32 x 32 parts, the infrared mosaics 64 x 64). The parts cover the raster completely and exactly, and
`index.json`, written last, says `complete` and records the source it was made from (its name, size and the time of its last change: the SHA-256 of the download is in `data/MANIFEST.tsv`, which has a line for every set too), the kind and quality, the georeferencing,
the no-data value and the proof. An original that is there next to its set and differs from what the set recorded (another size, or another time of its last change; a set made
before that time was recorded must be younger than the original) is a new raster: the game and `check-data` read the original and `convert-data` makes its set again. **A set that is not complete is never read, and the original is deleted only after the proof:** every part is decoded and compared with
its source; a lossless set is then read back through the reader of the game and compared sample for sample with the original (a lossy one is
judged by its error); a JPEG is restored byte for byte and a FITS file rebuilt byte for byte, from the header that the set keeps. What cannot be stored exactly keeps its original, and
`convert-data` says why (`kept`, which is no failure and no exit code). That is the case for a palette, transparency-keyed or less than 8 bit PNG that is a data raster (reading it as pictures
would replace its values with colours), for an animated PNG and a TIFF of more than one image (a set holds one picture), for a TIFF whose samples index a colour map, whose
photometric interpretation is not grey with black at zero or RGB, or whose orientation is not rows from the top and columns from the left (a set would hold other values or a
mirrored picture), and for a GeoTIFF that is placed by a model transformation (a set would not know where it lies); a GeoTIFF is stored with its scale and tie point,
which is what the game uses, not with its projection keys, and `convert-data` is meant for the equirectangular rasters of the table. An OpenEXR of floating-point
numbers that is to be stored lossless (a raster the converter does not know) is kept too: its sets hold 8-bit pictures, which would lose the numbers, and a set an
earlier version made of such a file is not trusted. A set is never made over a complete set that was made from another file, and an original that changed while its set was being proven is not deleted (both are reported as `failed` and the original stays).
The quarter-size copy of the 64k Milky Way (`*_quarter.jxlset`) records the set it was made from (`quarter_of.json`) and is never made over
a set of another file; a copy that does not record it (made by an earlier version) is not used beside the set, and `convert-data` makes it
again from the set (`make data` does it too, or `make convert`); when memory makes the converter cut the 16k Milky Way into tiles, the game's 4k picture is made from those tiles.

**No pixel is thrown away.** Every set keeps every pixel of its original, at its full size: a picture too big for the memory is
kept in tiles (the 64k Milky Way in 1024 of them, a 5 m CTX tile in chunks of 2048 pixels; `check-data --verify` decodes
all those of the 5 m tiles), and the original is deleted only after the proof above (every part decoded and compared with its source). The
smaller copies (the quarter of the 64k Milky Way, the quarter and the 1/16 overview of each CTX tile, the base maps of the
bodies beside their finer copies) are only added, like the mip-maps of a texture: a view takes the coarsest copy whose pixels
are not coarser than its own, and the full size as soon as the zoom needs it, down to the original pixels. A test checks that
the 64k Milky Way is whole (65536 x 32768, every tile) and drawn from it at every zoom finer than 79" a pixel, another every body
map against its data: Mercury (23040) and the relief of the Earth (21600) were cut to 16384 by an old limit and are now made at
the full size of their data.

The colour mosaic and the 5 m imagery are pictures, and stored lossy although the game derives the albedo, the surface class and, through them, an estimate of the thermal inertia from their
brightness (the THEMIS infrared maps that the thermal model also reads are lossless): the error is far below what those estimates tell apart (a mean error of 0.96 on a scale of 255
for the colour mosaic), and a lossless set would be roughly three to five times as big and need every original fetched again. That is a decision, kept in one place (`policy` in `src/convert.rs`, the colour mosaic
is `PICTURE_RUNTIME`, and `jxl::DEFAULT_DISTANCE` for the CTX chunks, or `MARS_JXL_DISTANCE` when they are made).

`marsrover convert-data [--list] [--keep-source] [--budget-gb N] [--jobs N] [PATTERN...]` (`make convert`) does this for the data folder; it
can be interrupted and run again, `--list` says what it would do and `--keep-source` keeps the originals. The game, `marsrover check-data`, the global map cache and
`tools/fetch_data.py` all count a complete set as the file itself, **so deleting the original never causes a new download**. The game reads a set by
decoding only the parts a window of the map touches (a cache keeps the recent ones); a place near a pole needs the parts of every
longitude, so loading it takes about two and a half times as long as it did from the original TIFF (12 to 24 s at the poles), while a place such as Gale (2 s) loads faster than from the TIFF (17 s).

**5 m CTX imagery is fetched in the background while you play.** The whole mosaic is 5.7 terapixels (several terabytes), so the
game works with one 4 x 4 degree tile at a time. The start screen says whether the tile you start in is on this computer; if not, a
screen says "downloading data..." (about 1.8 GB, 4 to 30 minutes) and the game begins when the tile is ready (Esc stops
waiting, the download goes on). Afterwards the game looks ahead: when the rover is within 8 km of a tile that is missing
(up to 25 km when it drives fast) the tile is asked for, the tile under the rover before the others, and it is downloaded,
unpacked and converted in background threads, so the controls, the clocks and the delayed telemetry never wait for it. The toast and
the SYSTEM page (F6, "5 m CTX imagery and other map data") say what each tile is doing: `downloading 612 / 1894 MB`, `unpacking the mosaic`,
`converting to JPEG XL 240 / 577`, `ready`, or `failed: ... asks again in 10 min`.

What a tile goes through, and what the game sees of it:

1. A partial download resumes with a range request. When the complete ZIP is present, conversion can resume even offline.
   Only one program can unpack and convert the tile at a time. The operating system releases the lock in `data/_work` on exit.
2. The mosaic is converted to lossy JPEG XL chunks of 2048 x 2048 pixels (distance 1.5) and a small overview. The memory the
   converter needs is estimated before it starts (a few hundred MB per worker, far below the 32 GB budget of the other conversions).
   Every chunk is decoded again and compared with what was encoded; a chunk that does not come back as it was made fails the
   conversion, nothing of it is kept, and the tile is tried again later (the zip that was fetched is kept for that). `tile.json` in the tile's folder records what was checked and the memory used.
3. Only then does the folder appear in `data/ctx/`, whole and in one step, and the zip and the unpacked mosaic are deleted. The renderer and the
   simulation never see a tile that is partly written, and until it is ready the ground is the 232 m colour map with procedural detail.
4. The running game takes the tile in without a restart, the commands in flight, the clocks and the telemetry untouched: the
   ground is built again in the background (about 3 s) and put in use when it is ready, with the terrain, camera and map caches
   refreshed. **The imagery decides the surface class, the albedo, the thermal inertia and the rocks, so it is not a purely visual change:** a
   tile that arrives while you drive counts for nothing within 50 m of where the rover was when it was taken in, and fully from 150 m on, so the ground under
   and around the rover stays what it was (no jump, no new slope, no collision, no lost rover) and what lies farther on is the finer one.
   A tile is taken in when it is within 30 km of the rover, or when the rover's camera or a close map shows ground of it with pixels
   of 100 m or finer; any other waits until you come near. If the rover has driven
   away from the place the ground was built for, that ground is never put in use: it is built again for where the rover is going to be
   (at once for three tries in a row, then a little later each time, from 2 s up to 20 s), and the old ground stays under the wheels
   meanwhile. A saved game keeps the tiles its ground was built with and where each arrival counts from, so a game loaded later stands on
   the same ground; a tile that became ready since arrives at the rover as if it came while driving.
   A tile made before the quarter-size copy existed (or whose copy cannot be read) gives the same 20 m means from its own 5 m chunks
   until it has one, and a copy that another program (`ctx-fetch`) adds while the game runs is noticed and read from then on.

The rover, orbiters and F3 map can request missing CTX tiles for distant ground with pixels of 100 m or finer.
This includes the view of a ridge from the 150 m mast. Press C to hold a target while the orbiter moves, F to
stop or resume tracking. A new tile appears as soon as the game can use it. The coarser imagery remains visible
while it loads. With `MARS_OFFLINE=1` the game can still pick up tiles installed by another program.

During play, CTX and sky surveys share one active download or conversion. Repeated requests share the same job.
The game gives priority to the rover and the center of the view and drops obsolete waiting requests. A change of
view leaves the active item running. Quitting freezes the queue before showing these choices.

| Key | What happens to the active item |
|---|---|
| 1, Enter or F | Finish this item and quit. No waiting item starts. |
| 2 or S | Stop and record the item in `saves/interrupted.txt`. The next launch retries it, including a sky tile. |
| 3 or D | Stop and discard this unfinished item. Completed data stays in place. |
| Esc or B | Return to the game and reopen the queue. |

Only complete tiles become available. The real tiles of the Murray Lab were registered one by one, so the images do not line up
perfectly across a tile border (a few pixels, measured on six borders of this computer's data): that is the data, not the game.

To fetch tiles ahead of time: `marsrover ctx-fetch presets` (the tiles of the first 14 places of the New game list, the classic ones),
`marsrover ctx-fetch all-places` (the tiles of every place of the list: 81 tiles, about 24 GB when converted; `make data` does it) or `marsrover ctx-fetch E136_N-08 ...`;
tiles downloaded by hand are imported with `marsrover ctx-import ZIP...`.

Below the resolution of the maps (a few metres) the terrain is invented: rocks, sand ripples, pebbles and small craters
follow the surface class and the randomness level, and are the same everywhere you look at the same place.
What a pixel shows below its ground cells (a zoomed-in camera on distant ground, an orbiter's close look) is drawn from the
pixel's own size: the 5 m imagery wherever a tile is here, and below the finest data of the place (the 5 m imagery, else the
232 m colour) procedural brightness and relief tied to the place and the seed, the same from the rover and both orbiters, and
stronger with the randomness level (from level 1 growing to twice just below 2, four times at 2). It only changes what the ground looks like:
the ground the rover drives on stays as its cells have it, also when a tile arrives.

Between the global overview and the local windows, the map and orbiter views use four additional resolutions
(about 412, 823, 1646 and 3292 metres per cell at the equator). The game builds `overview/mid_v1.bin` from the retained
elevation, colour and infrared rasters. It reads compressed tiles on demand and uses the coarser overview while this
cache is being prepared. Allow about 5 GiB for these levels and extra space for a rebuild. `make data` and `prepare-overview` also prepare these levels.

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
  detail below. The three coarsest levels hold the distant ground in windows four times as wide as the others: cells of 128 m
  (finer than the 200 m pixels of the elevation model) as far as 100 km from the camera, of 256 m to 230 km and of 512 m to 380 km,
  which is as far as the camera draws the ground (a ridge that stands over the horizon 200 km away is in the picture). The global
  maps are read at their own pixels 160 km to every side of the rover (less towards the poles, never less than 60 km), the
  elevation model and the colour mosaic 420 km. The camera picture is rendered by a column march into a cylindrical G-buffer (depth, albedo, light) from which all eleven
  camera modes are cheap post-processes (the 3D views read the elevation and slope of the ground at every pixel). Its samples are 0.9 of a
  pixel apart in the middle of the picture at any resolution and angle: the rows near the zenith and the nadir have fewer columns
  of their own, and each column holds only the rows the picture needs, so straight down or up costs no more than ahead. The sky is computed per pixel.
* Lens: up to a 110 degree field of view the camera is a pinhole (`r = f tan(theta)`, straight lines stay straight). Beyond that
  it is a lens `r = (f / s) tan(s theta)` with `s = 55 degrees / (half the field of view)`: the middle keeps the scale of the
  pinhole, the picture edge is stretched no more than that of a 110 degree picture, and 180 degrees shows everything from
  horizon to horizon. The sky, the objects, the waypoint marks and the compass tape all use the same projection.
* Radio level: the camera effects (snow, torn lines, dropouts, held frames) come from the quality of the link, which is a function of the real
  link, the random level and the radio level; level 0 skips the effects altogether. It is presentation only and never touches the simulation,
  but it is a parameter of the game: the form chooses it, a saved game (version 5) keeps it, and the Old-TV setting only decides how much of the effect is drawn.
* Sky: the Sun and its aureole, Phobos and Deimos (phase, and eclipsed in Mars' shadow), the planets and the Earth and Moon
  from the ephemeris with phase-dependent magnitudes, the stars and the Milky Way, clouds, and the two relay orbiters, placed from their
  orbits and drawn as black spheres 2 m across (the equatorial one, 400 km up, is in Mars' shadow for about a third of every orbit and never above the horizon
  beyond about 26 degrees of latitude; the polar one is a two-body ellipse at the critical inclination). The camera exposure looks at the sky as well as the ground, so a sunset or a
  dust storm is dim instead of blown out.
* Bodies up close (`bodies`, `globe`, `sky`, `game`): `astro` places the Sun, the planets, the Moon, Phobos, Deimos and, when their kernels are there, the larger
  moons of Jupiter and Saturn; `sky::SkyModel::resolved` picks the bodies that the camera magnifies to a disc (a radius of 0.9 pixel or more, a body that is lit and has
  a map); `globe::paint` casts a ray at each pixel against the triaxial ellipsoid of the body, turned as the IAU 2009 elements say at the moment its light left it (Earth seen from Mars is 3 to 22 minutes old, 1 to 5 degrees of its turn: the side in sight and its turn, 15 degrees an hour, are those of that moment; the Moon goes round Earth as the ephemeris has it), lit by the Sun (Lommel-Seeliger for a body without
  air, Minnaert for one with it) and covered with the map of the band of the camera (Saturn's rings with their shadows, the Sun with limb darkening); the thermal camera gets
  temperatures from `globe::paint_thermal` instead. `bodies::Library` reads `bodies.json` and the maps in a thread, so a map that is not loaded yet shows the body in its mean colour.
  The picture of an orbiter is put together by distance (`orbview::render`, `globe::mark_disc`): Phobos crossing Mars is in front of the ground in every
  camera, and one behind Mars is hidden. In the elevation views the key under the picture gives the heights of the ground in the view and, in a box
  of its own, those of each body shown (`globe::elevation_scales`): a body is coloured by its own map, never by the range of the Martian ground.
  On the map page the cone of the camera and the ground in an orbiter's picture are drawn where they lie, across the 180 degree meridian and round a pole (`mappage::across_edge`).
  The exposure follows the body that shows most of itself in the middle half of the picture (a spot meter, `globe::subject`: what the disc shows there is sampled, a sample counts
  when no ground, no object and no nearer body is in front of it; the weight is that share times one for the size of the body in pixels), because a planet is a thousand times brighter
  than the night around it. A disc bigger than the picture is metered wherever its centre is, and one that leaves the middle or goes behind something fades out smoothly; a body
  that the ground or an object hides (a Sun behind a ridge or a lander, a moon below the horizon of the terrain) sets neither the exposure nor the range of the thermal camera.
  The sky turns 0.004 degree a second, so at the narrow fields (down to one arc second) the model of the sky is placed again for the moment of the picture (`Game::retime_sky`, at most `fov / 5` seconds old,
  0.1 ms at the narrowest, 5 s at the widest views) and `Game::follow_body` aims the camera at the tracked body at every update, until a hand turns the camera or the body sets (a moon of Mars in the shadow of Mars is followed through it: `SkyModel::moon_in_shadow`). None of this touches the simulation,
  the clocks, the commands or the delays. Tests: `src/bodies.rs`, `src/globe.rs`, `src/sky.rs` and `src/game/sky_flow.rs` (a body followed for five minutes, a body that sets, Phobos followed through an eclipse, Earth at 0.01 degree in four bands,
  Jupiter, Saturn's rings), `src/render.rs` (a hidden body does not set the exposure), and the `selftest` step that points at every body above the horizon.
* Environment: pressure from altitude and season, a 1-D soil heat model for ground and air temperature, dust opacity with
  seasonal storms, wind, cosmic radiation and rare solar particle events, composition, light level, clouds.
* RTG: plutonium-238 has a half-life of 87.7 years (the commonly quoted "about 82" is a rounder figure from the
  older literature); the level starts at 100 % and is shown with seven decimals, and the electric output (52 kW when new) with
  ten significant digits on the system and sensor pages, so that both go down visibly within a minute (about 13 microwatts a
  second). A chart's "latest" value has at least the decimals of its grid labels, so a day of the RTG output reads 51.9979 kW, not 52.0.
* Saves are folders `saves/slotN/` (`meta.txt` is readable, `state.bin` is checksummed and compressed with zstd, the settled history is in blocks `seg-<hash>.bin` written once and checked against their hash when read, `save.lock` keeps two running programs from writing one slot at the same time); `saves/prefs.txt` keeps units, picture settings, chart scales and the randomness, radio level and climb ability that the New game form starts with.
* 5 m imagery that arrives while you drive: every game owns its tiles (`ctx::GameTiles`, made by `begin` for a new game or `resume` for a
  saved one), and a ground is built from a *view* of them (`ctx::TileSet`: the tiles and where each arrival counts from), not from whatever is in
  the folder, so a tile that another thread or program finishes never changes a ground that is already built, and a game being prepared (or left
  half-prepared) never touches the tiles of the game that runs. `take_in` adds the tiles that are ready and within 30 km (`take_in_also`: and those whose ground a view shows with fine pixels, however far), and remembers where the
  rover was; the terrain blends such a tile in by distance from that place (nothing within 50 m, all of it from 150 m), because the imagery sets the
  surface class, the albedo, the thermal inertia, the rocks and the dunes. `Game::manage_rebase` builds the new ground in the background and never
  puts in use one with a tile the ground under the rover lacks unless that tile counts from where the rover is (`reanchor` moves it there); the
  ground the simulation builds by itself (after a blackout) does the same through `GameTiles::view_at`. An arrival more than 2 km behind the rover is
  forgotten, and the ground is built again then, while the rover is away (`TileSet::blended_otherwise`, `GameTiles::keep_as`: a ground that counts
  a tile otherwise where the rover is than the ground it drives on is not put in use either). A save (version 7) records the tiles of the
  ground under the rover and their places. A chunk of a tile that cannot be decoded stays unreadable for every reader (the ground the rover drives on
  and the picture agree), and `CtxStore::retry_failed` tries it again every minute unless it lies within 150 m of the rover; one that reads now
  comes into every ground at once and the ground is built again, so the picture shows what the rover drives on. The store's jobs (`ensure`, `ensure_first`, `prioritize`) are shared by every caller, one download and conversion at a time process-wide, with the
  tile under the rover first. Tests: `src/game/ctx_flow.rs` plays the real game loop against a download fixture (cached tile, arrival while driving, a standing
  rover, failure and retry, slow conversion, offline, back and forth, a four-tile junction, the antimeridian, pause, leaving / saving / loading, quitting in
  each stage, the guard that rebuilds the ground, stale grounds while the rover turns and brakes, saves made before and after an arrival, preparing
  and leaving another game at every step, a rebuild that fails and is asked for again) and against the real data of this computer where it is there (`real_tiles_...`; the tile of Meridiani Planum is read through the store in `src/ctx.rs`).
* The data sets: a raster stored as JPEG XL is a folder of parts (`NAME.jxlset/`, see Data); `geo::GeoRaster` reads either the GeoTIFF or the set
  (a complete set is preferred), `mosaic::Mosaic` decodes the parts a window needs with a cache that holds at least one row of parts (so a window that wraps round
  the planet at a pole decodes each part once), and `convert` makes and proves the sets.
* Known limits, written down so that nobody takes them for bugs (none of them touches the pace of the game, the light-time delays or the simulation):
  * The real CTX tiles were registered one by one: a few pixels of seam at a border are in the data, and the sampler's bilinear taps stop at the edge of a tile (a sub-pixel effect). Where a tile begins, the texture changes with it.
  * The time a ground takes to build is estimated for a rover that drives at the speed of the clock. A blackout (which skips the clock) or a very long build can take the rover farther than that:
    the ground is then built again for where it is, at once three times in a row and then a little later each time; a ground that would change what is under the rover is never put in use.
  * The game recognizes a published CTX tile by its overview. It retries failed decodes, but a missing or damaged
    chunk may still need repair. Close the game and run `make ensure-data`. Keep the tile folder in place so the tool
    can reuse intact 5 m imagery, including areas outside the starting locations.
  * The read-back that proves a lossless set runs on all the cores whatever `--jobs` says; the memory it holds is at most one part of 32 MiB per core.
  * Bodies: the maps are single snapshots, only the Earth's thermal map is measured, the librations of the moons and the periodic terms of the IAU rotation models are left out, the moons of Jupiter and Saturn
    are lit by the Sun without the eclipses of their planet or of each other, the Milky Way is not hidden behind a disc, a planet is not seen in a bright daytime sky, and small bodies are not included.
  * The vehicles are black spheres 2 m across, not models of themselves, and they are drawn over whatever is farther in every
    kind of picture: seen from the rover by day, the air in front of an orbiter would hide its silhouette, and it is drawn all the same.
  * At one arc second over the widest picture the maps of some bodies stay coarser than the pixels of their discs and their pixels are
    drawn bigger, with made-up detail below them: the Earth (21600 pixels round of up to 300,000; the GIBS layers of one day at 16384, the Blue Marble of 21600 under the gaps),
    the Moon (8192 of up to 81,000: the LROC colour map; the 100 m WAC mosaic is shaded by its own low sun and is not used), Mercury
    (23040 of 45,000: all of its 665 m mosaic), Venus' clouds (2880), the giant planets (the HST maps,
    3600 for Jupiter), Ganymede (11520 of 13,300) and Ceres (7680 of 8,900), the latter two all their data, and Phobos and Deimos seen
    from an orbiter (all of their Viking maps).
  * `make bodies` needs Python 3 with numpy, OpenCV, Pillow and SciPy. It needs the GDAL command-line tools
    (`gdal_translate` and `gdalinfo`, with NetCDF) for pictures still in the source format. Loading all base maps
    adds about 2.1 GB. Higher resolution copies can add up to 6.6 GB. A close look at one body in a single camera
    adds 0.01 to 0.80 GB. Mercury's colour map is the largest. Radar, lidar and 3D views use its 0.53 GB relief map.
    The game loads higher resolutions on demand and can evict unused data under memory pressure.

## Source layout

| Module | Contents |
|---|---|
| `app`, `runner`, `cli`, `screens`, `ui`, `gfx`, `gl`, `audio` | the program without SDL, the SDL window and loop, command line, menu/setup/help/saves screens, widgets, software canvas, OpenGL presentation, procedural sound |
| `game`, `pages`, `panels`, `charts`, `mappage`, `mapview`, `prefs`, `units`, `autocam` | the console pages, charts (linear and log axes), maps, settings and display units, the auto camera |
| `sim`, `rover`, `recover`, `comms`, `telemetry`, `save`, `chaos`, `radio`, `setup`, `session` | simulation, machine (climb limits, the reductor gear), the recover planner, radio links (three paths), sensor channels, saved games, randomness level, radio level, start form, loading job |
| `astro`, `spk`, `clock`, `env`, `world`, `sky`, `stars`, `objects`, `bodies`, `globe` | ephemeris and geometry, environment model, sky, stars, human objects, the maps of the bodies of the sky and their painting as lit globes |
| `render`, `terrain`, `ground`, `region`, `rayobj`, `fx`, `dev` | 3D renderer, terrain clipmap, ground model, map windows, object ray casting, TV effect, development pictures |
| `geo`, `tiff`, `mosaic`, `convert`, `ctx`, `jxl`, `overview` | reading the big rasters (GeoTIFF, or the JPEG XL set that replaces it), the JPEG XL sets and their converter (`convert-data`), the CTX store with its background download, conversion and arrival of tiles, JPEG XL tools, global map cache |

`make test` runs the unit and integration tests through `tools/test_report.py`, which ends with a summary: how many passed, failed,
were ignored or filtered out, how many of the passes really checked something, and how many skipped themselves (a `SKIP` line) because a
prerequisite is missing (the data, `cjxl` / `djxl`, `curl`), counted by reason. Plain `cargo test` hides that, a test that skips still
passes. A test ends early only with such a line, and only when what it needs is not downloaded at all; data that is there but
does not open (damaged, half converted) fails the test. A computer without the data and the JPEG XL tools runs everything that needs
neither; `make test-real-data` is the gate for a computer that has everything (`check-data --all`, then the same run with `--strict`,
which fails when any test had to skip or was filtered out).
`make selftest` drives the real data through the screens listed above (not the loading and rover-lost screens).

## License

This application's source (`src/`, `tests/`, `tools/`, the `Makefile` and the documentation) is licensed under
[AGPL-3.0-only](LICENSE), the same licence as the author's `dng-monochrome`; `Cargo.toml` says the same. The source files carry no
per-file headers. Dependencies retain their respective licences, and the application's AGPL licence does not relicense
them: the Rust crates in `Cargo.lock` that `cargo metadata` shows for a normal build are all permissive (MIT, Apache-2.0,
BSD-2-Clause, BSD-3-Clause, Zlib, 0BSD, Unlicense, Unicode-3.0; none is copyleft), the DejaVu Sans Mono font built into the
game (`src/fonts`) keeps its own free licence (`src/fonts/DejaVu-LICENSE.txt`), SDL2 is zlib-licensed, and `cjxl` / `djxl` (libjxl,
BSD-3-Clause) and `curl` are only run as separate programs. Distributing a built binary means observing those notices.

**The data is not part of this repository and is not covered by the AGPL.** It is downloaded from the original publishers
(`make data`, and the CTX tiles and the finer sky survey tiles on demand), keeps their terms, and neither relicenses the code nor is relicensed by it.
The terms below were read from the publishers' pages when the data was chosen (December 2026); check the sources before
you redistribute anything.

| Data | Licence or terms | Credit and citation |
|---|---|---|
| HRSC+MOLA blended elevation, 200 m v2 (USGS Astropedia) | MOLA part CC0, HRSC part CC BY-SA 3.0 IGO (share-alike); USGS asks to cite the authors | Fergason, Hare, Laura (2018), *HRSC and MOLA Blended Digital Elevation Model at 200m v2*, Astrogeology PDS Annex, USGS; DLR, ESA, FU Berlin (HRSC); NASA GSFC (MOLA) |
| Viking MDIM 2.1 colour mosaic, 232 m | public domain, no use constraints (USGS) | USGS Astrogeology Science Center; NASA/JPL; colourised by NASA Ames |
| THEMIS infrared day v12 and night v14 mosaics, 100 m | public domain (USGS Astropedia); USGS asks to cite the authors | Edwards et al. (2011), doi:10.1029/2010JE003755; NASA/JPL-Caltech/Arizona State University |
| NAIF SPICE kernels: `naif0012.tls`, `pck00011.tpc`, `de440s.bsp`, `mar099s.bsp` | free for anyone to download and use, commercial use included; unmodified kernels may be redistributed; acknowledgement encouraged ([NAIF rules](https://naif.jpl.nasa.gov/naif/rules.html)) | NASA/JPL NAIF |
| Milky Way 2020 (NASA SVS 4851, `milkyway_2020_16k.exr`, `milkyway_2020_64k_gal.exr`) | public domain (NASA SVS: its content is public domain unless noted) | NASA/Goddard Space Flight Center Scientific Visualization Studio; Ernie Wright (USRA); from Gaia DR2 (ESA/Gaia/DPAC), Hipparcos-2, Tycho-2, Yale BSC, UCAC3 |
| Sky survey tiles from the CDS HiPS servers (alasky.cds.unistra.fr; the game downloads them for its own use and does not redistribute them) | the HiPS are CNRS/Unistra ([Aladin HiPS terms](https://cds.unistra.fr/aladin-org/licences_aladin.html)), the images keep the terms of each survey | "This research has made use of the HiPS service of CDS, Strasbourg Astronomical Observatory, France" (Fernique et al. 2015, A&A 578, A114) |
| DSS2 colour (STScI Digitized Sky Survey) | the plates are copyright of the California Institute of Technology (POSS-II) and of the UK STFC and the Anglo-Australian Observatory Board (UK Schmidt), distributed by agreement; MAST: free for scientific, educational and non-profit use, CC BY-NC-SA 4.0 ([DSS terms](https://archive.stsci.edu/dss/acknowledging.html)) | "The Digitized Sky Surveys were produced at the Space Telescope Science Institute under U.S. Government grant NAG W-2166. The images of these surveys are based on photographic data obtained using the Oschin Schmidt Telescope on Palomar Mountain and the UK Schmidt Telescope"; Lasker et al. 1996 |
| Pan-STARRS1 DR1 (colour from z and g) | PS1 Science Consortium, public archive at MAST | Chambers et al. 2016, arXiv:1612.05560; the PS1 Surveys were made possible by the Institute for Astronomy, the University of Hawaii, the Pan-STARRS Project Office and its partners |
| 2MASS colour (J, H, K) | public (IPAC/NASA) | "This publication makes use of data products from the Two Micron All Sky Survey, which is a joint project of the University of Massachusetts and the Infrared Processing and Analysis Center/California Institute of Technology, funded by NASA and the NSF"; Skrutskie et al. 2006 |
| GALEX GR6/7 colour | public (STScI/MAST, NASA) | NASA GALEX; Bianchi et al. 2017 |
| AllWISE W3 (12 micrometres) | public (IPAC/NASA) | "This publication makes use of data products from the Wide-field Infrared Survey Explorer, which is a joint project of the University of California, Los Angeles, and the Jet Propulsion Laboratory/California Institute of Technology, funded by NASA"; Wright et al. 2010 |
| Haslam 408 MHz, reprocessed | public (NASA LAMBDA) | Haslam et al. 1982; Remazeilles et al. 2015, MNRAS 451, 4311 |
| NVSS (1.4 GHz) | Associated Universities, Inc.; NRAO, a facility of the NSF operated under cooperative agreement by AUI | Condon et al. 1998, AJ 115, 1693 |
| SUMSS (843 MHz) | (c) School of Physics, University of Sydney: publication and reproduction for scholarly, educational and private non-commercial use | Bock, Large and Sadler 1999; Mauch et al. 2003, MNRAS 342, 1117 |
| AT-HYG v4.0 star catalogue | CC BY-SA 4.0 (share-alike) | astronexus/athyg; from Hipparcos and Tycho-2 (ESA), Gaia DR3 (ESA/Gaia/DPAC), Yale Bright Star Catalogue, Gliese-Jahreiss |
| Global CTX mosaic V01, 5 m tiles (on demand) | no licence text found on the publisher's pages; the images are NASA MRO CTX data: cite and acknowledge, fetch one tile at a time | Dickson et al. (2024), *Earth and Space Science*, doi:10.1029/2024EA003555; Caltech Murray Lab; MRO CTX: Malin Space Science Systems, NASA/JPL |
| Human objects and rover traverses (azmth.space) | CC BY 4.0 (every file carries its own `license` and `citation` fields) | "azmth.space Mars mission catalogue", https://azmth.space/mars/data; data from NASA/JPL-Caltech (MMGIS, PDS Imaging Node), Washington University Analyst's Notebook, CNSA / GRAS (Zhurong, CC BY 4.0) |
| NAIF SPICE kernels `jup365.bsp` and `sat441.bsp` (the moons of Jupiter and of Saturn) | the same NAIF rules as the other kernels | NASA/JPL NAIF |
| Pictures of the Sun, Earth, Moon, Venus and Deimos: NASA SDO (HMI and AIA), Suomi NPP VIIRS by NASA GIBS, Blue Marble Next Generation, LRO WAC colour map (NASA SVS), Pioneer Venus Orbiter, NASA 3D Resources | NASA content is generally not subject to copyright in the United States; educational and informational use, computer simulations included, is allowed, NASA is to be acknowledged and no endorsement implied ([NASA media usage guidelines](https://www.nasa.gov/nasa-brand-center/images-and-media/)) | NASA/SDO and the AIA, EVE and HMI science teams; "We acknowledge the use of imagery provided by services from NASA's Global Imagery Browse Services (GIBS), part of NASA's Earth Science Data and Information System (ESDIS)"; NASA Earth Observatory (Blue Marble); NASA/GSFC/Arizona State University (LRO); NASA/Ames (Pioneer Venus) |
| Maps of Mercury, the Moon (LOLA albedo), Phobos, Io, Europa, Ganymede, Callisto and Titan (USGS Astropedia): MESSENGER MDIS colour mosaic, Viking mosaic with the DLR control, Voyager and Galileo mosaics, Cassini ISS mosaic | public domain (USGS-authored data; [USGS copyrights and credits](https://www.usgs.gov/information-policies-and-instructions/copyrights-and-credits)); USGS asks for credit | USGS Astrogeology Science Center; NASA/JPL-Caltech; MESSENGER: NASA/Johns Hopkins University Applied Physics Laboratory/Carnegie Institution of Washington; Cassini ISS: NASA/JPL/Space Science Institute; Phobos: DLR |
| LRO Mini-RF global S-band mosaic of the Moon, S1, 32 pixels a degree (PDS Geosciences Node) | NASA PDS data, public domain (NASA content is generally not subject to copyright) | NASA/GSFC/Johns Hopkins University Applied Physics Laboratory, LRO Mini-RF team; PDS Geosciences Node, Washington University in St. Louis |
| Hubble OPAL global maps of Jupiter, Saturn, Uranus and Neptune (STScI/MAST) | public archive data; the programme asks for an acknowledgement | "This work used data acquired from the NASA/ESA HST Space Telescope, associated with OPAL program (PI: Simon, GO13937), and archived by the Space Telescope Science Institute, which is operated by the Association of Universities for Research in Astronomy, Inc., under NASA contract NAS 5-26555. All maps are available at http://dx.doi.org/10.17909/T9G593."; Simon et al. (2015), *ApJ* 812, 55; Wong et al. (2020), *ApJS* 247, 58 |
| Fonts (the only data inside the source) | public domain ("Public domain font. Share and enjoy.") | X11 misc-fixed 6x13 and 10x20 bitmap fonts, compiled into `src/font_data.rs` by `tools/gen_font.py` |

Everything else (sounds, terrain detail below the map resolution, the sky and the pictures) is generated by the program. The files the
game builds from the data (`overview/overview_v1.bin`, the star caches and the 4k Milky Way picture in `sky/`) and every `*.jxlset` folder
(the JPEG XL sets that replace the GeoTIFF, PNG, JPEG, FITS and OpenEXR files, the JPEG XL tiles in `ctx/`)
are adaptations and keep the terms of their sources, share-alike included; they live in the git-ignored `data/` and must
not be committed. When you share screenshots, credit the agencies and projects above (for example "azmth.space" and
NASA/JPL), and respect the share-alike terms of the CC BY-SA sources.
