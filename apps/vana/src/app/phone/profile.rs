//! `GET` and `PUT /api/profile`: the rider's age, weight and FTP, set as
//! the PROFILE page sets them, and the heart rates they give.
use super::Maybe;
use crate::app::Runtime;
use crate::screens::profile::Field;
use core::fmt::Write;
use device_api::server::Request;
use firmware_services::http::query_value;

impl Runtime {
    pub(super) fn profile_reply(&mut self, id: u32) {
        let shown = self.profile_shown();
        let mut json = heapless::String::<80>::new();
        let _ = write!(
            json,
            r#"{{"age":{},"weight_kg":{},"ftp":{},"lthr":{},"max_hr":{}}}"#,
            Maybe(shown.age),
            Maybe(shown.weight),
            shown.ftp,
            shown.lthr,
            Maybe(shown.max_heart()),
        );
        self.reply(id, 200, Some(json.as_str()));
    }

    /// The phone sets the rider's age, weight or FTP, each held to the
    /// PROFILE page's range and saved as the page saves it; one value out
    /// of range changes none.
    pub(super) fn set_rider(&mut self, request: &Request, now: u64) {
        const ASKED: [(&str, Field); 3] = [
            ("age", Field::Age),
            ("weight_kg", Field::Weight),
            ("ftp", Field::Ftp),
        ];
        let mut values = [None; 3];
        let mut valid = true;
        for (value, (key, field)) in values.iter_mut().zip(ASKED) {
            if let Some(text) = query_value(&request.query, key) {
                *value = text.parse().ok().filter(|v| field.holds(*v));
                valid &= value.is_some();
            }
        }
        if !valid || values.iter().all(Option::is_none) {
            return self.reply(request.id, 400, Some(r#"{"error":"profile"}"#));
        }
        for (value, (_, field)) in values.into_iter().zip(ASKED) {
            if let Some(value) = value {
                self.set_profile(field, value, now);
            }
        }
        self.display.redraw();
        self.profile_reply(request.id);
    }
}
