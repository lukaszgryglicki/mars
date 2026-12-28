#!/usr/bin/env python3
"""Download the Mars data set (about 69 GB; with the 5 m tiles of the places of the New game list about 215 GB) into ./data (resumable, several connections per file) and store its raster
images as JPEG XL.

The game itself needs about 63 GB of it (the files of spice/de440s, spice/mar099s, dem, imagery, sky, objects and gravity):
  tools/fetch_data.py dem imagery de440s mar099s naif0012 pck00011 sky objects gravity
The other 6 GB are the pictures of the Sun, the planets, the dwarf planets, the asteroids Ceres and Vesta and the moons (data/bodies),
the kernels jup365, sat441, ura184 (part 3), nep097, plu060 and codes_300ast for their orbits, and the OpenNGC catalogue of
galaxies, for the sky bodies at the highest zoom of the cameras and the telescopes (see below); without them the game works as
before and the bodies are plain discs.

usage: tools/fetch_data.py [--data DIR] [--conns N] [--memory-cap GB] [--list] [--audit] [--no-convert] [name-substring ...]
  --audit          offline check of downloads and retained sets against MANIFEST.tsv
  --data DIR       where the data goes (default: $MARS_DATA, else ./data in this repository)
  --conns N        connections per big file (default 12)
  --memory-cap GB  the most memory the conversions to JPEG XL may use (default: $MARS_MEMORY_CAP, else 32; at least 1):
                   a computer with less memory cuts the big rasters into more, smaller tiles
  --list           show every file, where it comes from and whether it is already in DIR; downloads nothing
  --no-convert     keep the rasters as they were downloaded (see below)
  name-substring   only the files whose path contains one of these words (for example: dem sky spice bodies)
Run it again after an interruption: finished files are skipped and partial ones are resumed.
A whole run (no name-substring, no --list or --no-convert) then also makes the maps of the bodies that are missing, incomplete or
out of date (tools/make_bodies.py --repair), downloads the 5 m CTX tiles of every place of the New game list that are not here yet
(`marsrover ctx-fetch all-places`) and ends with what `marsrover check-data --all` says, which fails the run when anything is
still missing: after it the game starts at once anywhere on that list. It is the same command to fill in whatever is missing later.
The USGS host limits every connection to about 1 MB/s, so each big file is split in N ranges
that are fetched in parallel with curl and written in place (sparse .part file + .state file).
A file whose size the server does not give comes in ranges too when the answer to a request for its first byte tells the size,
and otherwise over one connection (begun again after an interruption); it is kept only when the transfer ended where the
answer itself marks its end.
The pictures of the Sun, the planets and their moons (data/bodies, about 6 GB with the kernels)
are turned into the maps that the game shows at the highest zoom by tools/make_bodies.py (make bodies).

The coarse maps of the infrared, ultraviolet, thermal and radio sky (2MASS, GALEX, WISE W3, Haslam 408 MHz, NVSS and SUMSS from
the CDS HiPS servers, about 20,600 tiles in data/sky/hips) come through `marsrover sky-fetch` after the files (selected by the
words sky or hips); their detailed maps, and those of the visible sky (DSS2, Pan-STARRS), are downloaded by the game when a view
needs them.

Every raster image (TIFF, PNG, JPEG, FITS, OpenEXR) is stored as JPEG XL once it is downloaded: `marsrover convert-data` (the game,
built with `make release`, and the libjxl tools cjxl and djxl are needed) cuts it into tiles that fit in the memory cap (32 GB unless
--memory-cap says otherwise), lossy for the pictures and lossless for the measurements, proves that the tiles give it back, and
deletes the original. The result is the
folder NAME.jxlset next to where the file was; it counts as the file for this tool, so the original is not downloaded again.
Without the game or the tools the rasters stay as they are, and the game reads them as before.
"""
import errno
import hashlib
import json
import os
import re
import subprocess
import sys
import threading
import time

import jxlset

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DATA = os.path.abspath(os.environ.get("MARS_DATA") or os.path.join(ROOT, "data"))
NAIF = "https://naif.jpl.nasa.gov/pub/naif/generic_kernels"
SVS = "https://assets.science.nasa.gov/content/dam/science/cds/svs/a000000/a004800/a004851"
USGS = "https://planetarymaps.usgs.gov/mosaic"

FILES = [
    (NAIF + "/lsk/naif0012.tls", "spice/naif0012.tls"),
    (NAIF + "/pck/pck00011.tpc", "spice/pck00011.tpc"),
    (NAIF + "/spk/planets/de440s.bsp", "spice/de440s.bsp"),
    (NAIF + "/spk/satellites/mar099s.bsp", "spice/mar099s.bsp"),
    ("https://codeberg.org/astronexus/athyg/media/branch/main/data/athyg_40.csv.gz", "sky/athyg_40.csv.gz"),
    (SVS + "/milkyway_2020_16k.exr", "sky/milkyway_2020_16k.exr"),
    # the same Milky Way at 65536 x 32768 (20 arcseconds a pixel), in galactic coordinates (the equatorial 64k map is not
    # published); the game samples it through the rotation from equatorial to galactic coordinates, without resampling it
    (SVS + "/milkyway_2020_64k_gal.exr", "sky/milkyway_2020_64k_gal.exr"),
    (USGS + "/Mars/HRSC_MOLA_Blend/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif",
     "dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif"),
    (USGS + "/Mars_Viking_MDIM21_ClrMosaic_global_232m.tif",
     "imagery/Mars_Viking_MDIM21_ClrMosaic_global_232m.tif"),
    (USGS + "/Mars_MO_THEMIS-IR-Night_mosaic_60N60S_100m_v14.tif",
     "imagery/Mars_MO_THEMIS-IR-Night_mosaic_60N60S_100m_v14.tif"),
    (USGS + "/Mars_MO_THEMIS-IR-Day_mosaic_global_100m_v12.tif",
     "imagery/Mars_MO_THEMIS-IR-Day_mosaic_global_100m_v12.tif"),
]

# azmth.space (CC BY 4.0): where the human hardware on Mars is, and the real paths of the rovers. Small files, kept as they are.
AZMTH = "https://azmth.space/data"
SMALL = [(AZMTH + "/" + n, "objects/" + n) for n in ("mars-sites.csv", "mars-sites.json", "mars-sites.metadata.json", "mars-missions.json")]
SMALL += [(AZMTH + "/mars-traverses/%s.json" % n, "objects/traverse_%s.json" % n)
          for n in ("curiosity", "ingenuity", "opportunity", "perseverance", "sojourner", "spirit", "zhurong")]

# The sky bodies at the highest zoom of the cameras (a field of 0.01 degree is 36 arcseconds wide, so from Mars Venus, Jupiter
# and the Earth fill it): real pictures of the Sun, the planets and the larger moons, and the orbits of the moons of Jupiter
# and Saturn. Public NASA / USGS / ESA-STScI data, see the README for the credits; tools/make_bodies.py makes the maps from them.
SAT = NAIF + "/spk/satellites"
OPAL = "https://archive.stsci.edu/hlsps/opal"
SDO = "https://sdo.gsfc.nasa.gov/assets/img/latest"
GIBS = ("https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi?SERVICE=WMS&REQUEST=GetMap&VERSION=1.1.1&STYLES=&SRS=EPSG:4326"
        "&BBOX=-180,-90,180,90&WIDTH=4096&HEIGHT=2048&TIME=2021-06-21&LAYERS=%s&FORMAT=%s")
BMNG = "https://assets.science.nasa.gov/content/dam/science/esd/eo/images/bmng/bmng-topography-bathymetry/march"
NASA3D = "https://assets.science.nasa.gov/content/dam/science/cds/3d/resources/image"
WIKI = "https://upload.wikimedia.org/wikipedia/commons"

FILES += [
    (SAT + "/jup365.bsp", "spice/jup365.bsp"),
    (SAT + "/sat441.bsp", "spice/sat441.bsp"),
    (USGS + "/Mercury_MESSENGER_MDIS_Basemap_MD3Color_Mosaic_Global_665m.tif", "bodies/mercury/messenger_md3_color_665m.tif"),
    (BMNG + "/world.topo.bathy.200403.3x21600x10800.jpg", "bodies/earth/bmng_topo_bathy_200403_21600x10800.jpg"),
    ("https://assets.science.nasa.gov/content/dam/science/cds/svs/a000000/a004700/a004720/lroc_color_poles_8k.tif", "bodies/moon/lroc_color_poles_8k.tif"),
    (USGS + "/Lunar_LRO_LOLA_Albedo_Global_10ppd.tif", "bodies/moon/lola_albedo_1064nm_10ppd.tif"),
    (USGS + "/Phobos_Viking_Mosaic_40ppd_DLRcontrol.tif", "bodies/phobos/viking_mosaic_40ppd.tif"),
    (USGS + "/Io_GalileoSSI-Voyager_Global_Mosaic_ClrMerge_1km.tif", "bodies/io/galileo_voyager_clrmerge_1km.tif"),
    (USGS + "/Europa_Voyager_GalileoSSI_global_mosaic_500m.tif", "bodies/europa/voyager_galileo_500m.tif"),
    (USGS + "/Ganymede_Voyager_GalileoSSI_Global_ClrMosaic_1435m.tif", "bodies/ganymede/voyager_galileo_clr_1435m.tif"),
    (USGS + "/Callisto_Voyager_GalileoSSI_global_mosaic_1km.tif", "bodies/callisto/voyager_galileo_1km.tif"),
    (USGS + "/Titan_ISS_P19658_Mosaic_Global_4km.tif", "bodies/titan/cassini_iss_938nm_4km.tif"),
]

SMALL += [
    (SDO + "/latest_4096_HMIIF.jpg", "bodies/sun/sdo_hmi_continuum_4096.jpg"),
    (SDO + "/latest_4096_1700.jpg", "bodies/sun/sdo_aia_1700_4096.jpg"),
    (NASA3D + "/mars---deimos/Mars%20-%20Deimos.tif", "bodies/deimos/nasa3d_viking_deimos.tif"),
    (WIKI + "/b/bc/Venuspioneeruv.jpg", "bodies/venus/pioneer_venus_orbiter_uv.jpg"),
    (GIBS % ("VIIRS_SNPP_CorrectedReflectance_TrueColor", "image/jpeg"), "bodies/earth/gibs_viirs_truecolor_20210621.jpg"),
    (GIBS % ("VIIRS_SNPP_CorrectedReflectance_BandsM11-I2-I1", "image/jpeg"), "bodies/earth/gibs_viirs_swir_nir_red_20210621.jpg"),
    (GIBS % ("VIIRS_SNPP_Brightness_Temp_BandI5_Day", "image/png"), "bodies/earth/gibs_viirs_bt_i5_day_20210621.png"),
    (GIBS % ("VIIRS_SNPP_Brightness_Temp_BandI5_Night", "image/png"), "bodies/earth/gibs_viirs_bt_i5_night_20210621.png"),
    ("https://gibs.earthdata.nasa.gov/colormaps/v1.3/VIIRS_Brightness_Temp_BandI5.xml", "bodies/earth/gibs_viirs_bt_i5_colormap.xml"),
]
# The same four layers at 16384 x 8192 (2.4 km a pixel) for the fine maps of the Earth that the cameras use at their highest zoom:
# GIBS gives at most 8192 x 4096 at a time, so each layer comes in four quarters (q0 north-west, q1 north-east, q2 south-west,
# q3 south-east).
GIBS_QUARTER = ("https://gibs.earthdata.nasa.gov/wms/epsg4326/best/wms.cgi?SERVICE=WMS&REQUEST=GetMap&VERSION=1.1.1&STYLES=&SRS=EPSG:4326"
                "&BBOX=%s&WIDTH=8192&HEIGHT=4096&TIME=2021-06-21&LAYERS=%s&FORMAT=%s")
GIBS_QUARTERS = (("q0", "-180,0,0,90"), ("q1", "0,0,180,90"), ("q2", "-180,-90,0,0"), ("q3", "0,-90,180,0"))
SMALL += [(GIBS_QUARTER % (bbox, layer, fmt), "bodies/earth/gibs_viirs_%s_20210621_16k_%s.%s" % (name, q, ext))
          for layer, fmt, name, ext in (("VIIRS_SNPP_CorrectedReflectance_TrueColor", "image/jpeg", "truecolor", "jpg"),
                                        ("VIIRS_SNPP_CorrectedReflectance_BandsM11-I2-I1", "image/jpeg", "swir_nir_red", "jpg"),
                                        ("VIIRS_SNPP_Brightness_Temp_BandI5_Day", "image/png", "bt_i5_day", "png"),
                                        ("VIIRS_SNPP_Brightness_Temp_BandI5_Night", "image/png", "bt_i5_night", "png"))
          for q, bbox in GIBS_QUARTERS]
# HST WFC3 maps of the giant planets (OPAL, MAST): 360 degrees of longitude, calibrated to I/F by the factors in the README
for planet, cycle, year, filters in (
        ("jupiter", 24, "2017a", ("f275w", "f395n", "f467m", "f502n", "f547m", "f631n", "f658n", "fq889n")),
        ("saturn", 25, "2018a", ("f275w", "f343n", "f467m", "f502n", "f631n", "f658n", "f763m", "fq727n")),
        ("uranus", 22, "2014a", ("f467m", "f547m", "f658n", "f845m", "fq727n")),
        ("neptune", 23, "2016a", ("f467m", "f547m", "f657n", "f763m", "f845m"))):
    SMALL += [("%s/cycle%d/%s/hlsp_opal_hst_wfc3-uvis_%s-%s_%s_v1_globalmap.fits" % (OPAL, cycle, planet, planet, year, f),
               "bodies/%s/opal_%s_%s.fits" % (planet, year, f)) for f in filters]
SMALL += [(OPAL + "/cycle24/jupiter/hlsp_opal_hst_wfc3-uvis_jupiter-2017b_f343n_v1_globalmap.fits", "bodies/jupiter/opal_2017b_f343n.fits"),
          (OPAL + "/cycle24/jupiter/hlsp_opal_hst_wfc3-uvis_jupiter-2017_all_v3_readme.txt", "bodies/jupiter/opal_readme.txt"),
          (OPAL + "/cycle25/saturn/hlsp_opal_hst_wfc3-uvis_saturn-2018_all_v2_readme.txt", "bodies/saturn/opal_readme.txt"),
          (OPAL + "/cycle22/uranus/hlsp_opal_hst_wfc3-uvis_uranus-2014_all_v2_readme.txt", "bodies/uranus/opal_readme.txt"),
          (OPAL + "/cycle23/neptune/hlsp_opal_hst_wfc3-uvis_neptune-2016_all_v3_readme.txt", "bodies/neptune/opal_readme.txt")]

# What the telescopes of the orbiters (and the rover's cameras at their highest zoom) find in the sky besides: the dwarf planets,
# the two largest asteroids, the larger moons of Saturn, Uranus and Neptune, their orbits, and the galaxies of the OpenNGC
# catalogue (CC BY-SA 4.0, Mattia Verga; pinned to one commit so that the file does not change under the game).
NAIF_AST = NAIF + "/spk/asteroids"
TMAPS = "https://maps.jpl.nasa.gov/tmaps/pix"
FILES += [
    (SAT + "/plu060.bsp", "spice/plu060.bsp"),
    (SAT + "/ura184_part-3.bsp", "spice/ura184_part-3.bsp"),
    (SAT + "/nep097.bsp", "spice/nep097.bsp"),
    (NAIF_AST + "/codes_300ast_20100725.bsp", "spice/codes_300ast_20100725.bsp"),
    (USGS + "/Ceres_Dawn_FC_DLR_global_20ppd_Oct2015.tif", "bodies/ceres/dawn_fc_dlr_global_20ppd.tif"),
    (USGS + "/Vesta_Dawn_FC_HAMO_Mosaic_Global_74ppd.tif", "bodies/vesta/dawn_fc_hamo_global_74ppd.tif"),
    (USGS + "/Pluto_NewHorizons_Global_Mosaic_300m_Jul2017_8bit.tif", "bodies/pluto/new_horizons_global_300m.tif"),
    (USGS + "/Charon_NewHorizons_Global_Mosaic_300m_Jul2017_8bit.tif", "bodies/charon/new_horizons_global_300m.tif"),
    (USGS + "/Enceladus_Cassini_mosaic_global_110m.tif", "bodies/enceladus/cassini_global_110m.tif"),
    (USGS + "/Tethys_Cassini_mosaic_global_293m.tif", "bodies/tethys/cassini_global_293m.tif"),
    (USGS + "/Dione_Cassini_Voyager_mosaic_global_154m.tif", "bodies/dione/cassini_voyager_global_154m.tif"),
    (USGS + "/Rhea_Cassini_Voyager_mosaic_global_417m.tif", "bodies/rhea/cassini_voyager_global_417m.tif"),
    (USGS + "/Iapetus_Cassini_Voyager_mosaic_global_783m.tif", "bodies/iapetus/cassini_voyager_global_783m.tif"),
]
SMALL += [
    ("https://assets.science.nasa.gov/content/dam/science/psd/solar/2023/09/p/i/a/1/PIA17214_unlabeled.png", "bodies/mimas/cassini_pia17214.png"),
    ("https://assets.science.nasa.gov/content/dam/science/psd/photojournal/pia/pia07/pia07775/PIA07775.jpg", "bodies/phoebe/cassini_pia07775.jpg"),
    (TMAPS + "/ura1vuu2.jpg", "bodies/ariel/voyager_jpl_1440.jpg"),
    (TMAPS + "/ura2vuu2.jpg", "bodies/umbriel/voyager_jpl_1440.jpg"),
    (TMAPS + "/ura3vuu2.jpg", "bodies/titania/voyager_jpl_1440.jpg"),
    (TMAPS + "/ura4vuu2.jpg", "bodies/oberon/voyager_jpl_1440.jpg"),
    (TMAPS + "/ura5vuu2.jpg", "bodies/miranda/voyager_jpl_1440.jpg"),
    (TMAPS + "/nep1vuu2.jpg", "bodies/triton/voyager_jpl_1440.jpg"),
    ("https://raw.githubusercontent.com/mattiaverga/OpenNGC/d839b002484f4de9b3c3ead060df2bf12bc1e072/database_files/NGC.csv", "sky/openngc_NGC.csv"),
]

# What the other cameras see of the bodies: the radar (Magellan's mosaic of Venus, Cassini's SAR of Titan), the relief that
# the 3D cameras, the lidar and the radar show (the global elevation models: names that begin with dem_ are stored lossless),
# and the cloud tops of Venus in the thermal infrared (Akatsuki LIR, four days months apart: together they see most of it).
AKATSUKI_LIR = "https://data.darts.isas.jaxa.jp/pub/pds3/extras/vco_lir_l3_v1.1/vcolir_7008/data/l3d/netcdf"
FILES += [
    (USGS + "/Venus_Magellan_C3-MDIR_Global_Mosaic_2025m.tif", "bodies/venus/magellan_c3mdir_radar_2025m.tif"),
    (USGS + "/Venus_Magellan_Topography_Global_4641m_v02.tif", "bodies/venus/dem_magellan_gtdr_4641m.tif"),
    (USGS + "/Titan_SAR_HiSAR_MosaicThru_T104_Jan2015_clon180_128ppd.tif", "bodies/titan/cassini_sar_hisar_128ppd.tif"),
    (USGS + "/Mercury_Messenger_USGS_DEM_Global_665m_v2.tif", "bodies/mercury/dem_messenger_665m.tif"),
    (USGS + "/Ceres_Dawn_FC_HAMO_DTM_DLR_Global_60ppd_Oct2016.tif", "bodies/ceres/dem_dawn_hamo_60ppd.tif"),
    (USGS + "/Vesta_Dawn_HAMO_DTM_DLR_Global_48ppd.tif", "bodies/vesta/dem_dawn_hamo_48ppd.tif"),
    (USGS + "/Pluto_NewHorizons_Global_DEM_300m_Jul2017_16bit.tif", "bodies/pluto/dem_new_horizons_300m.tif"),
    (USGS + "/Charon_NewHorizons_Global_DEM_300m_Jul2017_16bit.tif", "bodies/charon/dem_new_horizons_300m.tif"),
    ("https://www.ngdc.noaa.gov/mgg/global/relief/ETOPO2022/data/60s/60s_surface_elev_gtif/ETOPO_2022_v1_60s_N90W180_surface.tif",
     "bodies/earth/dem_etopo_2022_60s.tif"),
    ("https://imbrium.mit.edu/DATA/LOLA_GDR/CYLINDRICAL/IMG/LDEM_16.IMG", "bodies/moon/dem_lola_ldem_16.img"),
]
# The radar map of the Moon (LRO Mini-RF, S band, the first Stokes parameter, 32 pixels a degree; PDS Geosciences Node, 265 MB):
# the only global radar map of a body besides Venus and Titan; no radar has mapped Jupiter, Saturn, Uranus or Neptune.
MINIRF = "https://pds-geosciences.wustl.edu/lro/lro-l-mrflro-5-global-mosaic-v1/lromrf_1001/data/32ppd"
SMALL += [(MINIRF + "/global_s1_32ppd_simp_0c.img", "bodies/moon/minirf_s1_32ppd.img"),
          (MINIRF + "/global_s1_32ppd_simp_0c.lbl", "bodies/moon/minirf_s1_32ppd.lbl")]
SMALL += [
    (USGS + "/Phobos_ME_HRSC_DEM_Global_2ppd.tif", "bodies/phobos/dem_me_hrsc_2ppd.tif"),
    (USGS + "/Enceladus/enceladus_cassini_iss_shapemodel_bland_2019/enceladus_2019pm_topography.tif", "bodies/enceladus/dem_cassini_bland_2019.tif"),
]
SMALL += [(AKATSUKI_LIR + "/%s/lir_%s_pic_l3d_v10.nc" % (rev, when), "bodies/venus/akatsuki_lir_%s.nc" % when)
          for rev, when in (("r0004", "20160115_104625"), ("r0010", "20160315_083114"), ("r0016", "20160518_092056"), ("r0022", "20160723_073016"))]
# and in the ultraviolet (Akatsuki UVI at 365 nm, the dark absorber of the cloud tops): seven lit halves of 2016 and 2017 whose
# middles are 40 to 60 degrees of longitude apart, so that together they go round the planet.
AKATSUKI_UVI = "https://data.darts.isas.jaxa.jp/pub/pds3/extras/vco_uvi_l3_v1.1/vcouvi_7008/data/l3b/netcdf"
SMALL += [(AKATSUKI_UVI + "/%s/uvi_%s_365_l3b_v21.nc" % (rev, when), "bodies/venus/akatsuki_uvi_%s.nc" % when)
          for rev, when in (("r0014", "20160505_151714"), ("r0018", "20160616_091729"), ("r0022", "20160723_065128"), ("r0024", "20160814_001721"),
                            ("r0034", "20161206_171214"), ("r0038", "20170118_235444"), ("r0042", "20170302_184946"))]

# The gravity field of Mars for the gravity sensor (JPL MRO120G, Konopliv et al., PDS Geosciences Node; public domain): the
# spherical harmonic coefficients to degree and order 120, a table kept as it is.
PDS_GRAVITY = "https://pds-geosciences.wustl.edu/mro/mro-m-rss-5-sdp-v1/mrors_1xxx/data/shadr"
SMALL += [
    (PDS_GRAVITY + "/jgmro_120g_sha.tab", "gravity/jgmro_120g_sha.tab"),
    (PDS_GRAVITY + "/jgmro_120g_sha.lbl", "gravity/jgmro_120g_sha.lbl"),
]


def utc():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def log(msg):
    print(utc() + " " + msg, flush=True)


def final_content_length(headers):
    """The Content-Length of the last response in a header dump (curl -L prints a block for every redirect)."""
    blocks = [b for b in headers.replace("\r", "").split("\n\n") if b.strip()]
    for line in blocks[-1].splitlines() if blocks else []:
        if line.lower().startswith("content-length:"):
            try:
                return int(line.split(":", 1)[1])
            except ValueError:
                return None
    return None


def last_response(headers):
    """The header lines of the last response in a header dump, in lower case (curl -L prints a block for every redirect, and
    the trailers of a chunked answer in a block after its own)."""
    blocks = [b.strip().lower() for b in headers.replace("\r", "").split("\n\n")]
    blocks = [b for b in blocks if b.startswith("http/")]
    return blocks[-1].splitlines() if blocks else []


def marks_its_end(lines):
    """Whether the answer with these header lines (last_response) marks the end of its own body: by its length, by chunks, or by
    the frames of HTTP/2 and 3. One that does not ends when the connection does, and so does one that was cut short."""
    return bool(lines) and (lines[0].startswith(("http/2", "http/3")) or any(
        h.startswith("content-length:") or h.startswith("transfer-encoding:") and "chunked" in h for h in lines[1:]))


def remote_size(url):
    """The size the server gives for the file; None when it answers without one (no Content-Length); a request that fails is an error."""
    # -f: an error page (404 ...) has a Content-Length too, and must not be taken for the file; when the last
    # request fails, the redirect before it must not be taken for the file either
    r = subprocess.run(["curl", "-sfIL", "--max-time", "60", url], capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError("no Content-Length for " + url)
    return final_content_length(r.stdout)


def ranged_size(url, hdr):
    """The size of a file that the server gives no Content-Length for, when it answers a request for the first byte with that
    byte alone and the size of the whole (206, Content-Range: bytes 0-0/SIZE): the file then comes in ranges like any other.
    None when it answers with the file in another way; a request that fails is an error. curl dumps the headers into `hdr`."""
    with subprocess.Popen(["curl", "-sfL", "--connect-timeout", "30", "--max-time", "60", "-D", hdr, "-r", "0-0", url], stdout=subprocess.PIPE) as p:
        # a server that ignores the range sends the whole file: two bytes of it tell, and the rest is not fetched
        body = p.stdout.read(2)
        p.kill()
    try:
        with open(hdr, encoding="latin-1") as f:
            lines = last_response(f.read())
        os.remove(hdr)
    except OSError:
        lines = []
    status = lines[0].partition(" ")[2].lstrip() if lines else ""
    if not status.startswith("2"):
        raise RuntimeError("no answer to the request for the first byte of " + url)
    if status.startswith("206") and len(body) == 1:
        for line in lines[1:]:
            if line.startswith("content-range:"):
                total = re.fullmatch("bytes 0-0/(0|[1-9][0-9]*)", line.split(":", 1)[1].strip())
                return int(total.group(1)) if total else None
    return None


class Job:
    def __init__(self, url, dest, size, conns):
        if size <= 0:
            raise RuntimeError("the server reports an empty file for " + url)
        self.url, self.dest, self.size = url, dest, size
        self.part, self.state = dest + ".part", dest + ".state"
        n = conns if size > 64 * 1024 * 1024 else 1
        self.seg = -(-size // n)
        self.n = -(-size // self.seg)
        self.done = [0] * self.n
        self.lock = threading.Lock()
        self.fail = None
        self.fd = None
        if os.path.exists(self.state) and os.path.exists(self.part) and os.path.getsize(self.part) == size:
            # progress counts only together with the part file it describes (a new part file is all zeros)
            try:
                with open(self.state) as f:
                    st = json.load(f)
                if st["size"] == size and st["seg"] == self.seg and len(st["done"]) == self.n:
                    self.done = [min(max(int(d), 0), self.seg_len(i)) for i, d in enumerate(st["done"])]
            except (OSError, ValueError, KeyError, TypeError):
                pass
        self.save()  # the state exists before the part file does: a part file without one is never trusted
        self.fd = os.open(self.part, os.O_RDWR | os.O_CREAT)
        os.ftruncate(self.fd, size)

    def seg_len(self, i):
        return min(self.seg, self.size - i * self.seg)

    def save(self):
        with self.lock:
            done = list(self.done)
            if self.fd is not None:
                os.fsync(self.fd)  # the data the state vouches for is on disk
            tmp = self.state + ".tmp"
            with open(tmp, "w") as f:
                json.dump({"size": self.size, "seg": self.seg, "done": done}, f)
                f.flush()
                os.fsync(f.fileno())
            os.replace(tmp, self.state)

    def is_range_reply(self, hdr, start, end):
        """True when the answer curl dumped into `hdr` is the 206 for exactly the range that was asked for."""
        try:
            with open(hdr, encoding="latin-1") as f:
                blocks = [b for b in f.read().replace("\r", "").split("\n\n") if b.strip()]
        except OSError:
            return False
        lines = blocks[-1].splitlines() if blocks else []
        if not lines or " 206" not in lines[0]:
            return False
        for line in lines[1:]:
            if line.lower().startswith("content-range:"):
                return line.split(":", 1)[1].strip().lower() == "bytes %d-%d/%d" % (start, end, self.size)
        return False

    def worker(self, i):
        tries = 0
        while self.done[i] < self.seg_len(i) and self.fail is None:
            start = i * self.seg + self.done[i]
            end = i * self.seg + self.seg_len(i) - 1
            hdr = "%s.hdr%d" % (self.part, i)
            # -f: no error page as data; -y/-Y: a transfer below 1 kB/s for a minute is stalled, and is tried again
            p = subprocess.Popen(["curl", "-fsSL", "--connect-timeout", "30", "-y", "60", "-Y", "1024", "-D", hdr,
                                  "-r", "%d-%d" % (start, end), self.url], stdout=subprocess.PIPE)
            checked = False
            try:
                while True:
                    buf = p.stdout.read(1 << 20)
                    if not buf:
                        break
                    if not checked:
                        # a server that ignores the range (200 and the whole file) must not be written at this offset
                        checked = self.is_range_reply(hdr, start, end)
                        if not checked:
                            log("  %s: the server did not answer with the requested range" % os.path.basename(self.dest))
                            break
                    buf = memoryview(buf)[:self.seg_len(i) - self.done[i]]
                    try:
                        while len(buf):
                            # pwrite may take only part of the data: what is counted is what was written
                            n = os.pwrite(self.fd, buf, i * self.seg + self.done[i])
                            if n <= 0:
                                raise OSError(errno.EIO, "the disk took no data")
                            self.done[i] += n
                            buf = buf[n:]
                    except OSError as e:
                        self.fail = "cannot write %s: %s" % (os.path.basename(self.part), e)
                        return
            finally:
                if p.poll() is None:
                    p.kill()
                p.wait()
                try:
                    os.remove(hdr)
                except OSError:
                    pass
            if self.done[i] < self.seg_len(i):
                tries += 1
                if tries > 200:
                    self.fail = "segment %d keeps failing" % i
                    return
                time.sleep(10)

    def run(self):
        threads = [threading.Thread(target=self.worker, args=(i,), daemon=True) for i in range(self.n)]
        t0, base = time.time(), sum(self.done)
        for t in threads:
            t.start()
        last = t0
        while any(t.is_alive() for t in threads):
            time.sleep(5)
            self.save()
            if time.time() - last >= 120:
                last = time.time()
                got = sum(self.done)
                log("  %s %.1f%% %.2f MB/s" % (os.path.basename(self.dest), 100.0 * got / self.size,
                                              (got - base) / 1e6 / (time.time() - t0)))
        if self.fail or sum(self.done) != self.size:
            raise RuntimeError(self.fail or "incomplete")
        os.fsync(self.fd)
        os.close(self.fd)


class Stream:
    """A file whose size the server does not tell (no Content-Length, and no answer to a range that gives it), fetched over one
    connection from its first byte: there is nothing to resume by, so a transfer that fails begins again, a few times. It is
    whole only when curl saw the end that the answer itself marks (its length, its last chunk, the end of its HTTP/2 stream):
    an answer that just ends with the connection is refused, because one that was cut short would look the same, and so is a
    page of HTML (an error page that the server sends as if all were well)."""

    def __init__(self, url, dest):
        self.url, self.dest, self.size = url, dest, 0
        self.part, self.state = dest + ".part", dest + ".state"

    def run(self):
        hdr = self.part + ".hdr"
        log("  %s comes over one connection: the server does not say how long it is" % os.path.basename(self.dest))
        try:
            for attempt in range(5):
                if attempt:
                    time.sleep(10)
                # the state of ranges fetched earlier does not describe the part file that is written now
                for old in (self.state, self.part):
                    if os.path.exists(old):
                        os.remove(old)
                if subprocess.run(["curl", "-fsSL", "--connect-timeout", "30", "-y", "60", "-Y", "1024", "-D", hdr, "-o", self.part, self.url]).returncode != 0:
                    continue
                with open(hdr, encoding="latin-1") as f:
                    lines = last_response(f.read())
                if any(h.startswith("content-type:") and "text/html" in h for h in lines):
                    raise RuntimeError("the server answers %s with a page of HTML, not with the file (an error page?)" % self.url)
                if not marks_its_end(lines):
                    raise RuntimeError("the server neither says how long %s is nor marks where it ends: a transfer that was cut short would look the same" % self.url)
                size = os.path.getsize(self.part) if os.path.isfile(self.part) else 0
                if size <= 0:
                    raise RuntimeError("the server reports an empty file for " + self.url)
                with open(self.part, "rb+") as f:
                    os.fsync(f.fileno())  # on disk before it gets its name: no size tells later that a file is not whole
                self.size = size
                return
            raise RuntimeError("the transfer over one connection keeps failing")
        finally:
            for junk in ((hdr,) if self.size > 0 else (hdr, self.part)):
                if os.path.exists(junk):
                    os.remove(junk)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 22), b""):
            h.update(block)
    return h.hexdigest()


def fetch(url, rel, conns):
    dest = os.path.join(DATA, rel)
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    if not os.path.isfile(dest) and jxlset.present(dest):
        # the original was deleted when its JPEG XL set was proven good: that set is the file
        log("skip %s (stored as the JPEG XL set %s)" % (rel, os.path.basename(jxlset.set_dir(dest))))
        return
    size = remote_size(url)
    if size is None:
        size = ranged_size(url, dest + ".part.hdr")
    if size is None and os.path.isfile(dest) and os.path.getsize(dest) > 0:
        # there is no size to compare it with: a file has this name only once it came whole
        size = os.path.getsize(dest)
    if os.path.exists(dest) and os.path.getsize(dest) == size:
        log("skip %s (%d B already present)" % (rel, size))
        return
    t0 = time.time()
    job = Stream(url, dest) if size is None else Job(url, dest, size, conns)
    job.run()
    os.rename(job.part, dest)
    if os.path.exists(job.state):
        os.remove(job.state)
    size = job.size
    digest = sha256(dest)
    with open(os.path.join(DATA, "MANIFEST.tsv"), "a") as m:
        m.write("\t".join([utc(), rel, str(size), digest, url]) + "\n")
    dt = max(time.time() - t0, 1e-9)
    log("done %s %d B in %.0fs (%.1f MB/s) sha256=%s" % (rel, size, dt, size / 1e6 / dt, digest[:16]))


MAGIC = {".jpg": (b"\xff\xd8",), ".png": (b"\x89PNG",), ".tif": (b"II*\x00", b"MM\x00*", b"II+\x00"), ".fits": (b"SIMPLE",), ".xml": (b"<?xml",)}


def check_type(path, rel):
    """An error page saved under the name of a picture must not pass for it."""
    want = MAGIC.get(os.path.splitext(rel)[1].lower())
    if want:
        with open(path, "rb") as f:
            if not f.read(8).startswith(want):
                os.remove(path)
                raise RuntimeError("%s is not what its name says (an error page?)" % rel)


def fetch_small(url, rel):
    dest = os.path.join(DATA, rel)
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    if (os.path.exists(dest) and os.path.getsize(dest) > 0) or jxlset.present(dest):
        log("skip %s (already present)" % rel)
        return
    part = dest + ".part"
    subprocess.run(["curl", "-fsSL", "--retry", "5", "--connect-timeout", "30", "--max-time", "600", "-o", part, url], check=True)
    if rel.endswith(".json"):
        json.load(open(part))  # an error page or a cut-off answer is not JSON
    check_type(part, rel)
    os.replace(part, dest)
    size = os.path.getsize(dest)
    with open(os.path.join(DATA, "MANIFEST.tsv"), "a") as m:
        m.write("\t".join([utc(), rel, str(size), sha256(dest), url]) + "\n")
    log("done %s %d B" % (rel, size))


CONVERTIBLE = (".tif", ".tiff", ".png", ".jpg", ".jpeg", ".fits", ".exr")


def note_manifest(rel):
    """A line in MANIFEST.tsv for the set of rel (the size of its tiles and the hash of its index.json), once."""
    dest = os.path.join(DATA, rel)
    size, digest, note = jxlset.manifest_fields(dest)
    name = os.path.relpath(jxlset.set_dir(dest), DATA)
    path = os.path.join(DATA, "MANIFEST.tsv")
    try:
        with open(path) as f:
            if any(line.split("\t")[1:4:2] == [name, digest] for line in f):
                return
    except OSError:
        pass
    with open(path, "a") as m:
        m.write("\t".join([utc(), name, str(size), digest, note]) + "\n")


def convert(rel):
    """Stores the raster as a JPEG XL set and deletes the original, once the set is proven to give it back (marsrover
    convert-data). True when there is nothing to do or it is done; False when the conversion failed (the original is kept)."""
    dest = os.path.join(DATA, rel)
    if os.path.splitext(rel)[1].lower() not in CONVERTIBLE or not os.path.isfile(dest):
        return True
    if jxlset.marsrover() is None or not jxlset.tools_available():
        log("%s stays as it is: converting it to JPEG XL needs the game (make release) and the libjxl tools cjxl and djxl" % rel)
        return True
    log("converting %s to JPEG XL (marsrover convert-data)" % rel)
    done = jxlset.convert_data(DATA, rel)
    if jxlset.whole(dest) is not None:
        note_manifest(rel)
    if not done:
        log("FAILED the conversion of %s (the original is kept)" % rel)
    return done


SKY_HIPS = "sky/hips"


def fetch_sky():
    """The coarse tiles of the sky surveys (marsrover sky-fetch). False when some could not be downloaded."""
    log("downloading the coarse maps of the infrared, ultraviolet, thermal and radio sky (marsrover sky-fetch)")
    done = jxlset.sky_fetch(DATA)
    if done is None:
        log("%s: the game downloads them when it needs them (sky-fetch needs the game, make release, and the libjxl tools)" % SKY_HIPS)
        return True
    if not done:
        log("FAILED some tiles of %s (run it again)" % SKY_HIPS)
    return done


def names_revision(quarter):
    """Whether the quarter-size copy in the folder `quarter` names the revision of the set it was made from: its quarter_of.json
    gives the size of that picture in bytes, which is what the game and marsrover convert-data ask of it (quarter_revision in
    src/convert.rs). The file of an earlier version names only the picture, or is not there."""
    try:
        with open(os.path.join(quarter, "quarter_of.json")) as f:
            marker = json.load(f)
            size = marker["bytes"]
    except (OSError, ValueError, KeyError, TypeError):
        return False
    if type(size) is not int or not 0 <= size < 1 << 64:
        return False
    parent = quarter.removesuffix("_quarter.jxlset") + ".jxlset"
    try:
        with open(os.path.join(parent, "index.json")) as f:
            source = json.load(f)["source"]
        return (marker.get("of"), size, marker.get("mtime_ns")) == (source["name"], source["bytes"], source.get("mtime_ns"))
    except (OSError, ValueError, KeyError, TypeError):
        return True


def repair_sets():
    """A quarter-size copy of a picture (sky/*_quarter.jxlset) made by an earlier version does not name the revision of the set it
    was made from (quarter_of.json): the game does not use it, and marsrover convert-data makes it again from that set. True when
    there is nothing to do or it is done, False when it failed, None when it cannot be run (no build of the game, or no libjxl tools)."""
    sky = os.path.join(DATA, "sky")
    names = os.listdir(sky) if os.path.isdir(sky) else []
    stale = sorted("sky/" + d for d in names if d.endswith("_quarter.jxlset") and not names_revision(os.path.join(sky, d)))
    if not stale:
        return True
    log("making %s again from the set of its picture, which an earlier version did not name (marsrover convert-data)" % " ".join(stale))
    done = jxlset.convert_data(DATA, *stale)
    if done is None:
        log("%s: making it again needs the game (make release) and the libjxl tools; the game uses the whole picture meanwhile" % " ".join(stale))
    elif not done:
        log("FAILED to make %s again (the game uses the whole picture meanwhile)" % " ".join(stale))
    return done


def make_body_maps():
    """The maps of the Sun, the planets and their moons at the highest zoom (tools/make_bodies.py --repair), made from data/bodies
    for the bodies whose maps are missing, incomplete or out of date (bodies.json says which are made, and by what). True when
    they are all there, False when they could not be made."""
    log("making the maps of the Sun, the planets and their moons that are missing or out of date from data/bodies (tools/make_bodies.py --repair; all of them: about 30 minutes)")
    env = dict(os.environ)
    exe = jxlset.marsrover()
    if exe:
        env.setdefault("MARSROVER", exe)
    if subprocess.run([sys.executable, os.path.join(ROOT, "tools", "make_bodies.py"), "--data", DATA, "--repair"], env=env).returncode != 0:
        log("FAILED the maps of the bodies: tools/make_bodies.py needs Python 3 with numpy, OpenCV, Pillow and SciPy (see the README); "
            "the bodies are plain discs until `make bodies` makes them")
        return False
    return True


def fetch_places():
    """The 5 m CTX tiles of every place of the New game list (marsrover ctx-fetch all-places; only the missing ones, about 1.8 GB
    each to download), so that a game starts at once at any of them. True when they are all there, False when some failed,
    None when it cannot be run (no build of the game, or no libjxl tools)."""
    exe = jxlset.marsrover()
    if exe is None or not jxlset.tools_available():
        log("the 5 m tiles of the places: the game downloads each one when you play there (ctx-fetch needs the game, make release, and the libjxl tools)")
        return None
    log("downloading the 5 m CTX tiles of the places of the New game list that are not here yet (marsrover ctx-fetch all-places)")
    return subprocess.run([exe, "ctx-fetch", "--data", DATA, "all-places"]).returncode == 0


def check_data():
    """What `marsrover check-data --all` says of the data folder now: True when it is complete, False when anything is missing,
    None without a build of the game."""
    exe = jxlset.marsrover()
    if exe is None:
        return None
    return subprocess.run([exe, "check-data", "--all", "--data", DATA]).returncode == 0


def audit(todo):
    """Read only. The manifest hashes the index of a set and the bytes of an unconverted download."""
    records = {}
    try:
        with open(os.path.join(DATA, "MANIFEST.tsv")) as f:
            for line in f:
                fields = line.rstrip().split("\t")
                if len(fields) >= 4:
                    records[fields[1]] = fields[2:4]
    except OSError as e:
        print(e)
        return 1
    bad = unrecorded = 0
    for _, rel in todo:
        path = os.path.join(DATA, rel)
        try:
            if os.path.isfile(path):
                size, digest = os.path.getsize(path), sha256(path)
                if not size:
                    raise ValueError("empty file")
                if rel.endswith(".json"):
                    with open(path) as f:
                        json.load(f)
            elif (stored := jxlset.whole(path)):
                size, digest, _ = jxlset.manifest_fields(path)
                original = stored[1].get("source", {})
                if rel in records and str(original.get("bytes")) != records[rel][0]:
                    raise ValueError("original size differs from manifest")
                rel = os.path.relpath(jxlset.set_dir(path), DATA)
            else:
                raise ValueError("missing or incomplete")
            if rel not in records:
                print("%s: present, no historical digest for this representation" % rel)
                unrecorded += 1
                continue
            if records[rel] != [str(size), digest]:
                raise ValueError("size or SHA-256 differs from manifest")
        except (ValueError, OSError) as e:
            print("%s: %s" % (rel, e))
            bad += 1
    print("%d of %d downloads match the local manifest, %d without a historical digest, %d missing or damaged" %
          (len(todo) - bad - unrecorded, len(todo), unrecorded, bad))
    return int(bool(bad))


def main():
    global DATA
    args = sys.argv[1:]
    if "-h" in args or "--help" in args:
        print(__doc__.strip())
        return 0
    auditing = False
    conns, listing, words, converting = 12, False, [], True
    i = 0
    while i < len(args):
        a = args[i]
        if a in ("--conns", "--data", "--memory-cap"):
            if i + 1 >= len(args):
                print("%s needs a value (see --help)" % a, file=sys.stderr)
                return 2
            v = args[i + 1]
            if a == "--data":
                DATA = os.path.abspath(v)
            elif a == "--memory-cap":
                try:
                    gb = float(v)
                except ValueError:
                    gb = 0.0
                if not gb >= 1.0 or gb != gb or gb == float("inf"):
                    print("--memory-cap needs a number of GB, at least 1", file=sys.stderr)
                    return 2
                # the conversions (marsrover convert-data) read it from the environment
                os.environ["MARS_MEMORY_CAP"] = v
            elif v.isdigit() and int(v) > 0:
                conns = int(v)
            else:
                print("--conns needs a positive number", file=sys.stderr)
                return 2
            i += 2
        elif a == "--audit":
            auditing = True
            i += 1
        elif a == "--list":
            listing = True
            i += 1
        elif a == "--no-convert":
            converting = False
            i += 1
        elif a.startswith("-"):
            print("unknown option %s (see --help)" % a, file=sys.stderr)
            return 2
        else:
            words.append(a)
            i += 1
    todo = [(u, r) for u, r in FILES + SMALL if not words or any(w in r for w in words)]
    hips = not words or any(w in SKY_HIPS for w in words)
    if not todo and not hips:
        print("no file matches %s; the files are:" % " ".join(words), file=sys.stderr)
        for _, rel in FILES + SMALL:
            print("  " + rel, file=sys.stderr)
        return 2
    if auditing:
        return audit(todo)
    if listing:
        print("data folder: " + DATA)
        for url, rel in todo:
            path = os.path.join(DATA, rel)
            if os.path.isfile(path) and os.path.getsize(path) > 0:
                state = "present"
            elif jxlset.present(path):
                state = "JPEG XL"
            else:
                state = "missing"
            print("%-8s %s\n         %s" % (state, rel, url))
        if hips:
            print("%-8s %s\n         %s" % ("tiles", SKY_HIPS, "marsrover sky-fetch (the CDS HiPS servers; --list there says what is left)"))
        return 0
    unconverted = []
    for attempt in range(1, 4):
        failed = []
        for url, rel in todo:
            try:
                if (url, rel) in SMALL:
                    fetch_small(url, rel)
                else:
                    fetch(url, rel, conns)
            except Exception as e:
                log("FAILED %s: %s" % (rel, e))
                failed.append((url, rel))
                continue
            if converting and rel not in unconverted and not convert(rel):
                unconverted.append(rel)
        if not failed:
            log("all %d files complete" % len(todo))
            if unconverted:
                log("%d raster files could not be converted to JPEG XL and stay as they are: %s" % (len(unconverted), " ".join(unconverted)))
            sky = fetch_sky() if hips else True
            # a whole run (no words) leaves a folder to play with: the maps of the bodies and the 5 m tiles of every place too
            whole = True
            if not words and converting:
                whole = repair_sets() is not False
                exe = jxlset.marsrover()
                if exe and jxlset.tools_available():
                    whole = subprocess.run([exe, "prepare-overview", "--data", DATA]).returncode == 0 and whole
                whole = make_body_maps() and whole
                whole = fetch_places() is not False and whole
                whole = check_data() is not False and whole
            return 1 if unconverted or not sky or not whole else 0
        todo = failed
        log("pass %d finished, %d failed, retrying in 60 s" % (attempt, len(failed)))
        time.sleep(60)
    return 1


if __name__ == "__main__":
    sys.exit(main())
