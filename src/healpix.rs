//! HEALPix (Górski et al. 2005), the nested scheme: the grid that the HiPS surveys of the sky are cut along (`hips`).
//!
//! The sphere is 12 base pixels (faces), each cut into nside x nside pixels (nside = 2^order). A pixel of a face is
//! known by its column `x` and row `y` on the face; its nested number is `face * nside^2` followed by the bits of `x`
//! and `y` interleaved (`x` in the even bits, `y` in the odd ones), so that the four pixels of one pixel of the order
//! before have consecutive numbers.

use crate::util::V3;
use std::f64::consts::{FRAC_2_PI, TAU};

/// Where a direction falls on a face of the grid of `nside` pixels a side: the face (0 to 11) and the continuous
/// coordinates `x` and `y` on it, from 0 to `nside` (the pixel is their integer parts).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FacePoint {
    pub face: u8,
    pub x: f64,
    pub y: f64,
}

/// The face and the coordinates on it of the unit vector `d` (the z axis towards the pole of the frame, x towards
/// longitude 0) on the grid of `nside` pixels a side.
pub fn face_point(d: V3, nside: f64) -> FacePoint {
    let z = d.z.clamp(-1.0, 1.0);
    let za = z.abs();
    let tt = d.y.atan2(d.x).rem_euclid(TAU) * FRAC_2_PI; // 0 to 4
    let (face, x, y) = if za <= 2.0 / 3.0 {
        // the equatorial belt: the lines of the grid run up and down at 45 degrees
        let t1 = nside * (0.5 + tt);
        let t2 = nside * z * 0.75;
        let (jp, jm) = (t1 - t2, t1 + t2);
        let (ifp, ifm) = ((jp / nside).floor() as i64, (jm / nside).floor() as i64);
        let face = if ifp == ifm {
            ifp | 4
        } else if ifp < ifm {
            ifp
        } else {
            ifm + 8
        };
        (face, jm - ifm as f64 * nside, nside - (jp - ifp as f64 * nside))
    } else {
        // the polar caps; 1 - |z| from the distance to the axis, which keeps its precision next to the pole
        let ntt = (tt.floor() as i64).min(3);
        let tp = tt - ntt as f64;
        let s2 = (d.x * d.x + d.y * d.y) / (d.x * d.x + d.y * d.y + d.z * d.z).max(1e-300);
        let tmp = nside * (3.0 * s2 / (1.0 + za)).sqrt();
        let (jp, jm) = (tp * tmp, (1.0 - tp) * tmp);
        if z >= 0.0 {
            (ntt, nside - jm, nside - jp)
        } else {
            (ntt + 8, jp, jm)
        }
    };
    let inside = |v: f64| v.clamp(0.0, nside * (1.0 - f64::EPSILON));
    FacePoint { face: face.clamp(0, 11) as u8, x: inside(x), y: inside(y) }
}

/// Spreads the bits of `v` to the even bits.
fn spread(v: u64) -> u64 {
    let mut v = v & 0xFFFF_FFFF;
    v = (v | (v << 16)) & 0x0000_FFFF_0000_FFFF;
    v = (v | (v << 8)) & 0x00FF_00FF_00FF_00FF;
    v = (v | (v << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    v = (v | (v << 2)) & 0x3333_3333_3333_3333;
    (v | (v << 1)) & 0x5555_5555_5555_5555
}

/// The nested number of the pixel in column `x` and row `y` of face `face` of order `order`.
pub fn nest(order: u32, face: u8, x: u64, y: u64) -> u64 {
    ((face as u64) << (2 * order)) | spread(x) | (spread(y) << 1)
}

/// The nested number of the pixel of order `order` that the unit vector `d` falls in.
pub fn pixel(order: u32, d: V3) -> u64 {
    let p = face_point(d, (1u64 << order) as f64);
    nest(order, p.face, p.x as u64, p.y as u64)
}

/// The unit vector of a longitude and a latitude (degrees) in a frame whose z axis is the pole.
pub fn unit(lon_deg: f64, lat_deg: f64) -> V3 {
    let (lon, lat) = (lon_deg.to_radians(), lat_deg.to_radians());
    V3::new(lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin())
}

/// The rotation from the ICRF (equatorial J2000) to the galactic frame (the Hipparcos definition, ESA 1997, vol. 1,
/// section 1.5.3): the galactic vector is this matrix times the equatorial one.
pub const ICRF_TO_GALACTIC: [[f64; 3]; 3] = [
    [-0.054_875_560_416_215_4, -0.873_437_090_234_885_0, -0.483_835_015_548_713_2],
    [0.494_109_427_875_583_7, -0.444_829_629_960_011_2, 0.746_982_244_497_218_9],
    [-0.867_666_149_019_004_7, -0.198_076_373_431_201_5, 0.455_983_776_175_066_9],
];

/// A direction of the ICRF in the galactic frame.
pub fn galactic(d: V3) -> V3 {
    let m = &ICRF_TO_GALACTIC;
    V3::new(m[0][0] * d.x + m[0][1] * d.y + m[0][2] * d.z, m[1][0] * d.x + m[1][1] * d.y + m[1][2] * d.z, m[2][0] * d.x + m[2][1] * d.y + m[2][2] * d.z)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Directions (longitude, latitude in degrees) and their nested pixels at orders 0, 3, 12 and 20, as astropy-healpix
    /// 2.0.1 gives them (`HEALPix(nside=2**k, order='nested').lonlat_to_healpix`): random points over the sphere, and
    /// points next to the poles, on the edge of longitude 0 and next to the border of the polar caps (|z| = 2/3).
    const REF: [(f64, f64, [u64; 4]); 46] = [
        (225.034367978, 52.601224596, [2, 176, 46387048, 3040021610058]),
        (279.246848488, -33.338589416, [11, 747, 196059224, 12848937361961]),
        (108.059862568, 48.340385482, [1, 108, 28466032, 1865549874995]),
        (1.895509644, 39.975264541, [0, 42, 11150063, 730730559152]),
        (286.944994351, -3.676907004, [7, 473, 123998078, 8126338082041]),
        (109.091673655, -26.304958677, [9, 623, 163455367, 10712210989087]),
        (91.753051555, -6.306518248, [5, 335, 87848956, 5757269225755]),
        (181.637373225, 6.142102209, [6, 432, 113372077, 7429952441754]),
        (358.380102036, 35.825871006, [4, 319, 83781114, 5490679133752]),
        (223.984522599, 77.937520018, [2, 188, 49544881, 3246973362343]),
        (77.511131365, -42.810513778, [8, 534, 140069030, 9179563975716]),
        (220.514257538, -65.799422455, [10, 649, 170247460, 11157337569415]),
        (12.844900358, 1.706385368, [4, 283, 74204696, 4863079000352]),
        (167.834169117, 56.546714007, [1, 95, 24911849, 1632622989036]),
        (226.521451617, 1.617978166, [2, 128, 33571655, 2200152014829]),
        (178.874436742, -30.329371269, [6, 386, 101272923, 6637022341667]),
        (4.245849195, -37.966142450, [8, 554, 145470453, 9533551655244]),
        (249.131563517, -36.783040180, [10, 668, 175210860, 11482618949736]),
        (133.033071817, -82.993122497, [9, 576, 151195323, 9908736732725]),
        (298.817182729, -43.715489746, [11, 742, 194543316, 12749590807426]),
        (96.335749643, 49.522796860, [1, 107, 28251291, 1851476658574]),
        (183.524691553, 43.971501701, [2, 170, 44775485, 2934406195463]),
        (230.298180099, 28.916985416, [2, 141, 37021684, 2426253107969]),
        (32.938417823, 4.720071694, [4, 279, 73292055, 4803268172742]),
        (182.798005068, 47.960106973, [2, 171, 44996097, 2948864213927]),
        (130.055061245, 11.324657286, [1, 66, 17506276, 1147291313545]),
        (21.330591244, -12.987377894, [4, 272, 71532872, 4687978346021]),
        (116.293084653, -44.394964198, [9, 614, 161002581, 10551465180617]),
        (293.881717375, -13.951924382, [7, 464, 121746404, 7978772344239]),
        (352.349238388, 10.368792090, [4, 306, 80400498, 5269127055260]),
        (217.820251379, 16.021208846, [2, 137, 35947113, 2355830031263]),
        (243.522087773, -44.300694592, [10, 665, 174354393, 11426489522779]),
        (158.512848188, -31.390766851, [9, 604, 158586451, 10393121715652]),
        (144.899387317, -53.764266336, [9, 589, 154514517, 10126263428897]),
        (348.418098378, -34.749662681, [11, 727, 190778305, 12502847018539]),
        (241.835458540, -23.525666337, [10, 693, 181669679, 11905904138085]),
        (0.000000000, 89.999900000, [0, 63, 16777215, 1099511627771]),
        (123.400000000, -89.999990000, [9, 576, 150994944, 9895604649984]),
        (359.999990000, 0.000000000, [4, 293, 76895573, 5039428293973]),
        (0.000001000, 0.000000000, [4, 282, 74099370, 4856176356010]),
        (45.000000000, 41.800000000, [0, 15, 4194303, 274877891388]),
        (200.000000000, -41.820000000, [10, 681, 178612822, 11705569904880]),
        (90.000000000, 41.820000000, [1, 106, 27962026, 1832519400126]),
        (271.000000000, -41.800000000, [11, 746, 195733081, 12827563261048]),
        (10.000000000, 89.000000000, [0, 63, 16772908, 1099229308018]),
        (359.500000000, -88.500000000, [11, 704, 184565764, 12095701961673]),
    ];

    #[test]
    fn every_direction_falls_in_the_pixel_astropy_healpix_gives_at_every_order() {
        for (lon, lat, want) in REF {
            for (k, order) in [0u32, 3, 12, 20].into_iter().enumerate() {
                assert_eq!(pixel(order, unit(lon, lat)), want[k], "lon {} lat {} order {}", lon, lat, order);
            }
        }
    }

    #[test]
    fn a_pixel_holds_the_four_pixels_of_the_next_order_and_the_coordinates_grow_with_the_order() {
        for (lon, lat, _) in REF {
            let d = unit(lon, lat);
            for order in 0..20 {
                assert_eq!(pixel(order + 1, d) >> 2, pixel(order, d), "lon {} lat {} order {}", lon, lat, order);
                let (a, b) = (face_point(d, (1u64 << order) as f64), face_point(d, (1u64 << (order + 1)) as f64));
                assert!(a.face == b.face && (2.0 * a.x - b.x).abs() < 1e-6 && (2.0 * a.y - b.y).abs() < 1e-6, "{:?} {:?}", a, b);
            }
        }
    }

    #[test]
    fn the_galactic_frame_has_its_centre_and_its_north_pole_where_they_are_on_the_sky() {
        // the galactic centre (RA 266.405, Dec -28.936) and north pole (RA 192.859, Dec 27.128) of the definition
        let c = galactic(unit(266.404_996_7, -28.936_174_9));
        assert!((c.x - 1.0).abs() < 1e-8 && c.y.abs() < 1e-6 && c.z.abs() < 1e-6, "{:?}", c);
        let p = galactic(unit(192.859_481_2, 27.128_251_4));
        assert!((p.z - 1.0).abs() < 1e-8, "{:?}", p);
    }
}
