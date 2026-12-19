pub mod caption;
pub mod chip;
pub mod effort;
pub mod gauge;
pub mod home;
pub mod icon;
pub mod line;
pub mod map;
pub mod mark;
pub mod nav_header;
pub mod power;
pub mod profile;
pub mod reading;
pub mod ride_cell;
pub mod rides;
pub mod routes;
pub mod scale;
pub mod script;
pub mod segment;
pub mod sensor_facts;
pub mod sensor_head;
pub mod sensor_hint;
pub mod sensor_list;
pub mod sensor_search;
pub mod sheet;
pub mod space;
pub mod status;
pub mod total;
pub mod unit;
pub mod value;
pub mod zone;
pub mod zones;

use vana_domain::sensors::ant::device_type;
use vana_draw::icons::Sensor;

pub const fn sensor_icon(kind: u8) -> Sensor {
    match kind {
        device_type::HEART_RATE => Sensor::Heart,
        device_type::POWER => Sensor::Power,
        device_type::SPEED => Sensor::Speed,
        device_type::CADENCE => Sensor::Cadence,
        device_type::SPEED_CADENCE => Sensor::SpeedCadence,
        device_type::RADAR => Sensor::Radar,
        device_type::SHIFTING | device_type::SHIFTING_DI2 => Sensor::Shifting,
        device_type::FITNESS_EQUIPMENT => Sensor::Trainer,
        device_type::BIKE_LIGHTS => Sensor::Lights,
        _ => Sensor::Generic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensors_of_every_type_have_their_own_icon() {
        use device_type::*;
        let kinds = [
            HEART_RATE,
            POWER,
            SPEED,
            CADENCE,
            SPEED_CADENCE,
            RADAR,
            SHIFTING,
            FITNESS_EQUIPMENT,
            BIKE_LIGHTS,
            0,
        ];
        assert_eq!(
            kinds.map(sensor_icon),
            [
                Sensor::Heart,
                Sensor::Power,
                Sensor::Speed,
                Sensor::Cadence,
                Sensor::SpeedCadence,
                Sensor::Radar,
                Sensor::Shifting,
                Sensor::Trainer,
                Sensor::Lights,
                Sensor::Generic,
            ]
        );
        assert_eq!(sensor_icon(SHIFTING_DI2), Sensor::Shifting);
    }
}
