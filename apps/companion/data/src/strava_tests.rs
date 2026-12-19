//! Strava: the protocol on its own, then a phone whose passes upload to a
//! fake Strava that answers as the API does.

use super::{two_rides, Phone, NOW_MS};
use crate::strava::{self, App, Book, Entry, Reply, Tokens, Work, API, CALLBACK, SECRET, UPLOADS_PER_RUN};
use crate::sync::phone_id;
use exact_runner::auth::Session;
use crate::shapes::ContractValue;
use exact_runner::{Answer, DataError, FailureKind, Outcome, Request, Response, Value};
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, HashSet};

const NOW_S: i64 = (NOW_MS / 1000.0) as i64;
const SIX_HOURS: i64 = 6 * 3600;

fn app() -> App {
    App { id: "4242".into(), secret: "s3cret".into() }
}

fn tokens(expires_at: i64) -> Tokens {
    Tokens { access: "a1".into(), refresh: "r1".into(), expires_at, athlete: 7, name: "Patrik V".into() }
}

fn answer(status: u16, body: Json) -> Outcome {
    Outcome::Response(Response { status, headers: Vec::new(), body: body.to_string().into_bytes() })
}

fn form(body: &[u8]) -> BTreeMap<String, String> {
    String::from_utf8_lossy(body).split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()
}

/// The multipart field `name`'s value.
fn field(body: &[u8], name: &str) -> String {
    let text = String::from_utf8_lossy(body);
    let at = text.find(&format!("name=\"{name}\"")).expect("the field");
    let value = &text[at..][text[at..].find("\r\n\r\n").unwrap() + 4..];
    value[..value.find("\r\n").unwrap()].to_string()
}

/// Strava's API as the phone meets it.
#[derive(Default)]
pub(super) struct Strava {
    pub heard: Vec<String>,
    pub sessions: Vec<Session>,
    /// The scope the rider grants in the browser.
    pub scope: Option<&'static str>,
    pub access: String,
    pub refresh: String,
    rotations: u32,
    /// Activities by external id.
    pub activities: BTreeMap<String, u64>,
    /// Uploads still processing: their external id and the polls left.
    uploads: BTreeMap<u64, (String, u32)>,
    /// Polls an upload takes before its activity is ready.
    pub processing: u32,
    /// Statuses the API answers instead, one a request.
    pub refuse: Vec<u16>,
    pub offline: bool,
    pub files: Vec<Vec<u8>>,
    next: u64,
}

impl Strava {
    pub fn serve(&mut self, r: &Request, now_ms: f64) -> Outcome {
        if r.is_auth() {
            let session = Session::from_json(&String::from_utf8_lossy(&r.body)).unwrap();
            let url = format!("{}?state={}&code=c0de&scope={}", session.callback, session.state, self.scope.unwrap_or("read,activity:write,read_all"));
            self.sessions.push(session);
            return Outcome::Response(Response { status: 200, headers: Vec::new(), body: url.into_bytes() });
        }
        let path = r.url.strip_prefix(API).unwrap().to_string();
        self.heard.push(format!("{} {path}", r.method));
        if self.offline {
            return Outcome::Failed { kind: FailureKind::Network, message: "The network connection was lost.".into() };
        }
        let now_s = (now_ms / 1000.0) as i64;
        if path == "/oauth/token" {
            let f = form(&r.body);
            assert_eq!((f["client_id"].as_str(), f["client_secret"].as_str()), ("4242", "s3cret"));
            return match f["grant_type"].as_str() {
                "authorization_code" if f["code"] == "c0de" => {
                    (self.access, self.refresh) = ("a1".into(), "r1".into());
                    let athlete = json!({ "id": 7, "firstname": "Patrik", "lastname": "V" });
                    answer(200, json!({ "access_token": "a1", "refresh_token": "r1", "expires_at": now_s + SIX_HOURS, "athlete": athlete }))
                }
                "refresh_token" if f["refresh_token"] == self.refresh => {
                    self.rotations += 1;
                    self.access = format!("a{}", self.rotations + 1);
                    self.refresh = format!("r{}", self.rotations + 1);
                    answer(200, json!({ "access_token": self.access, "refresh_token": self.refresh, "expires_at": now_s + SIX_HOURS }))
                }
                _ => answer(400, json!({ "message": "Bad Request" })),
            };
        }
        if path == "/oauth/deauthorize" {
            return answer(200, json!({ "access_token": form(&r.body)["access_token"] }));
        }
        let bearer = r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.clone());
        if bearer != Some(format!("Bearer {}", self.access)) {
            return answer(401, json!({ "message": "Authorization Error" }));
        }
        if !self.refuse.is_empty() {
            return answer(self.refuse.remove(0), json!({ "message": "Rate Limit Exceeded" }));
        }
        if path == "/api/v3/uploads" {
            assert_eq!(r.method, "POST");
            assert_eq!(field(&r.body, "data_type"), "fit");
            let external = field(&r.body, "external_id");
            self.files.push(r.body.clone());
            self.next += 1;
            let id = 900 + self.next;
            if let Some(activity) = self.activities.get(&external) {
                let error = format!("{external} duplicate of <a href='/activities/{activity}' target='_blank'>Morning Ride</a>");
                return answer(201, json!({ "id": id, "error": error, "status": "There was an error processing your activity.", "activity_id": null }));
            }
            self.uploads.insert(id, (external, self.processing));
            return answer(201, json!({ "id": id, "error": null, "status": "Your activity is still being processed.", "activity_id": null }));
        }
        let id: u64 = path.strip_prefix("/api/v3/uploads/").and_then(|id| id.parse().ok()).expect("an upload's poll");
        let (external, left) = self.uploads.get_mut(&id).expect("a known upload");
        if *left > 0 {
            *left -= 1;
            return answer(200, json!({ "id": id, "error": null, "status": "Your activity is still being processed.", "activity_id": null }));
        }
        let activity = 5000 + id;
        self.activities.insert(external.clone(), activity);
        answer(200, json!({ "id": id, "error": null, "status": "Your activity is ready.", "activity_id": activity }))
    }

    fn count(&self, prefix: &str) -> usize {
        self.heard.iter().filter(|h| h.starts_with(prefix)).count()
    }
}

impl Phone {
    /// A phone whose build has Strava, connected as `tokens`.
    fn with_strava(tokens: Option<Tokens>) -> Phone {
        let mut secrets = vec![(crate::BOND.to_string(), b"bonded".to_vec())];
        if let Some(t) = &tokens {
            secrets.push((SECRET.to_string(), t.word().into_bytes()));
        }
        let mut phone = Phone::with(two_rides(), secrets);
        phone.vana.strava.app = Some(app());
        phone.strava.access = "a1".into();
        phone.strava.refresh = "r1".into();
        phone
    }

    fn stored_tokens(&self) -> Option<Tokens> {
        Tokens::read(self.store.get(SECRET))
    }

    fn strava_view(&mut self) -> crate::shapes::Strava {
        let Ok(Answer::Now(v)) = self.run("strava", &[]) else { panic!("strava did not settle") };
        assert_eq!(v, self.vana.strava_view().to_value());
        self.vana.strava_view()
    }

    fn book(&self) -> Book {
        *self.manifest().strava
    }
}

const RIDE16: &str = "ride16-1795400000";
const RIDE17: &str = "ride17-1795500720";

#[test]
fn the_authorize_url_asks_for_uploads_and_private_reads_back_at_vana_localhost() {
    assert_eq!(
        app().authorize_url("st4te"),
        "https://www.strava.com/oauth/mobile/authorize?client_id=4242&redirect_uri=vana%3A%2F%2Flocalhost&response_type=code&approval_prompt=auto&scope=read,read_all,activity:write&state=st4te"
    );
    assert_eq!(CALLBACK, "vana://localhost");
    assert_eq!(strava::fresh_state(&[0xab; 16]), "ab".repeat(16));
}

#[test]
fn each_sign_in_s_state_is_drawn_from_the_host() {
    let mut phone = Phone::with_strava(None);
    phone.run("stravaConnect", &[]).unwrap();
    phone.run("stravaConnect", &[]).unwrap();
    let states: Vec<&str> = phone.strava.sessions.iter().map(|s| s.state.as_str()).collect();
    assert_eq!(states.len(), 2);
    assert!(states.iter().all(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())), "{states:?}");
    assert_ne!(states[0], states[1]);
}

#[test]
fn a_request_strava_did_not_answer_waits_from_30_s_doubling_to_15_min() {
    let mut b = strava::retry(None, "offline".into(), NOW_MS);
    let mut waits = vec![b.next_ms - NOW_MS];
    for _ in 0..6 {
        b = strava::retry(Some(&b), "offline".into(), NOW_MS);
        waits.push(b.next_ms - NOW_MS);
    }
    assert_eq!(waits, [30_000.0, 60_000.0, 120_000.0, 240_000.0, 480_000.0, 900_000.0, 900_000.0]);
}

#[test]
fn a_poll_with_no_answer_waits_its_backoff_and_the_screen_rests_meanwhile() {
    let mut book = Book::default();
    book.for_athlete(7);
    book.read("c", "sha-c", NOW_MS);
    book.land("sha-c", &Reply::Processing(1), NOW_MS);
    book.land("sha-c", &Reply::Retry("offline".into()), NOW_MS);
    assert!(matches!(book.rides["sha-c"], Entry::Uploading { upload: 1, polls: 0, wait: Some(_) }));
    assert_eq!(book.next(&["c"], &HashSet::new(), NOW_MS + 5_000.0), None);
    assert!(!book.busy(&["c"], NOW_MS + 5_000.0));
    assert_eq!(book.next(&["c"], &HashSet::new(), NOW_MS + 30_000.0), Some(Work::Poll { sha: "sha-c".into(), upload: 1 }));
    assert!(book.busy(&["c"], NOW_MS + 30_000.0));
    book.land("sha-c", &Reply::Processing(1), NOW_MS + 30_000.0);
    assert!(matches!(book.rides["sha-c"], Entry::Uploading { polls: 1, wait: None, .. }), "an answer ends the wait");
}

#[test]
fn a_callback_gives_its_code_only_for_this_state_and_the_whole_scope() {
    let ok = "vana://localhost?state=s1&code=abc&scope=read,activity:write,read_all";
    assert_eq!(strava::callback(ok, "s1"), Ok("abc".into()));
    let encoded = "vana://localhost?state=s1&code=abc&scope=read%2Cactivity%3Awrite%2Cread_all";
    assert_eq!(strava::callback(encoded, "s1"), Ok("abc".into()));
    assert!(strava::callback(ok, "s2").unwrap_err().contains("another sign-in"));
    let denied = "vana://localhost?state=s1&error=access_denied";
    assert!(strava::callback(denied, "s1").unwrap_err().contains("denied"));
    for scope in ["read,read_all", "read,activity:write"] {
        let narrow = format!("vana://localhost?state=s1&code=abc&scope={scope}");
        assert!(strava::callback(&narrow, "s1").unwrap_err().contains("allow both"), "{scope}");
    }
}

#[test]
fn a_refresh_keeps_the_athlete_and_the_newest_refresh_token() {
    let first = br#"{"access_token":"a1","refresh_token":"r1","expires_at":100,"athlete":{"id":7,"firstname":"Patrik","lastname":"V"}}"#;
    let t = Tokens::grant(first, None).unwrap();
    assert_eq!((t.athlete, t.name.as_str(), t.expires_at), (7, "Patrik V", 100));
    let refreshed = Tokens::grant(br#"{"access_token":"a2","refresh_token":"r2","expires_at":200}"#, Some(&t)).unwrap();
    assert_eq!((refreshed.access.as_str(), refreshed.refresh.as_str(), refreshed.athlete), ("a2", "r2", 7));
    assert!(Tokens::grant(br#"{"access_token":"a2","refresh_token":"r2","expires_at":200}"#, None).is_err());
    assert!(tokens(NOW_S + 300).due(NOW_MS), "within ten minutes of its end");
    assert!(!tokens(NOW_S + SIX_HOURS).due(NOW_MS));
}

#[test]
fn an_upload_s_answer_reads_as_done_processing_duplicate_or_refused() {
    let r = |status: u16, body: Json| strava::reply(status, body.to_string().as_bytes());
    assert_eq!(r(201, json!({"id": 9, "error": null, "activity_id": null})), Reply::Processing(9));
    assert_eq!(r(200, json!({"id": 9, "error": null, "activity_id": 77})), Reply::Done(Some(77)));
    let dup = "abc.fit duplicate of <a href='/activities/123' target='_blank'>Ride</a>";
    assert_eq!(r(200, json!({"id": 9, "error": dup, "activity_id": null})), Reply::Done(Some(123)));
    assert_eq!(r(200, json!({"id": 9, "error": "abc.fit duplicate of activity 456", "activity_id": null})), Reply::Done(Some(456)));
    assert_eq!(r(200, json!({"id": 9, "error": "abc.fit duplicate of an activity", "activity_id": null})), Reply::Done(None));
    assert_eq!(r(200, json!({"id": 9, "error": "Improperly formatted data.", "activity_id": null})), Reply::Refused("Improperly formatted data.".into()));
    assert_eq!(r(401, json!({})), Reply::Unauthorized);
    assert_eq!(r(403, json!({})), Reply::Forbidden);
    assert_eq!(r(429, json!({})), Reply::Limited);
    assert_eq!(r(400, json!({"message": "Bad Request"})), Reply::Later("Bad Request".into()));
    assert!(matches!(r(502, json!({})), Reply::Retry(_)));
}

#[test]
fn the_multipart_body_carries_the_fit_as_synced_and_its_hash_as_external_id() {
    let fit: Vec<u8> = (0..=255).collect();
    let sha = strava::sha256(&fit);
    let (content_type, body) = strava::multipart(&fit, &sha);
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
    assert!(body.starts_with(format!("--{boundary}\r\n").as_bytes()));
    assert!(body.ends_with(format!("\r\n--{boundary}--\r\n").as_bytes()));
    assert_eq!(field(&body, "data_type"), "fit");
    assert_eq!(field(&body, "external_id"), format!("{sha}.fit"));
    assert!(body.windows(fit.len()).any(|w| w == fit.as_slice()), "the bytes verbatim");
}

#[test]
fn the_book_polls_first_then_a_few_rides_and_keeps_to_strava_s_budget() {
    let mut book = Book::default();
    book.for_athlete(7);
    let kept = ["c", "b", "a"];
    let mut tried = HashSet::new();
    assert_eq!(book.next(&kept, &tried, NOW_MS), Some(Work::Read("c".into())));
    book.read("c", "sha-c", NOW_MS);
    book.land("sha-c", &Reply::Processing(1), NOW_MS);
    assert_eq!(book.next(&kept, &tried, NOW_MS), Some(Work::Poll { sha: "sha-c".into(), upload: 1 }));
    tried.insert(strava::poll_key("sha-c"));
    tried.extend((0..UPLOADS_PER_RUN).map(|i| strava::read_key(&format!("x{i}"))));
    assert_eq!(book.next(&kept, &tried, NOW_MS), None, "a run's share is spent");

    book.read("b", "sha-b", NOW_MS);
    book.land("sha-b", &Reply::Later("Bad Request".into()), NOW_MS);
    book.read("a", "sha-a", NOW_MS);
    book.land("sha-a", &Reply::Refused("Improperly formatted data.".into()), NOW_MS);
    assert_eq!(book.next(&kept, &HashSet::from([strava::poll_key("sha-c")]), NOW_MS), None, "b waits out its backoff, a never goes");
    assert_eq!(book.status(&kept, NOW_MS), "0 rides on Strava, 1 uploading, 1 to upload, 1 refused");
    book.land("sha-c", &Reply::Done(Some(5)), NOW_MS);
    assert!(book.on_strava("c"));
    assert_eq!(book.status(&kept, NOW_MS), "1 ride on Strava, 1 to upload, 1 refused");

    for _ in 0..180 {
        book.spend(NOW_MS);
    }
    assert!(!book.can_spend(NOW_MS));
    assert!(book.can_spend(NOW_MS + 900_000.0), "the next quarter hour");
    book.limited(NOW_MS + 900_000.0);
    assert!(!book.can_spend(NOW_MS + 900_000.0));
    assert!(book.can_spend(NOW_MS + 1_800_000.0));

    book.for_athlete(8);
    assert!(book.rides.is_empty(), "another athlete holds none of these");
}

#[test]
fn connecting_opens_strava_in_the_browser_and_keeps_the_tokens() {
    let mut phone = Phone::with_strava(None);
    let v = phone.strava_view();
    assert!(v.available && !v.connected);
    let Ok(Answer::Now(done)) = phone.run("stravaConnect", &[]) else { panic!("did not connect") };
    assert_eq!(done, crate::shapes::Outcome { ok: true, text: "Connected to Strava as Patrik V".into() }.to_value());
    let session = &phone.strava.sessions[0];
    assert_eq!(session.callback, "vana://localhost");
    assert!(session.url.starts_with("https://www.strava.com/oauth/mobile/authorize?client_id=4242&"));
    assert!(session.url.ends_with(&format!("&state={}", session.state)));
    assert_eq!(phone.strava.heard, ["POST /oauth/token"]);
    assert_eq!(phone.stored_tokens().map(|t| (t.athlete, t.refresh)), Some((7, "r1".into())));
    let v = phone.strava_view();
    assert!(v.connected && v.problem.is_empty());
    assert_eq!(v.athlete, "Patrik V");
    assert_eq!(v.status, "0 rides on Strava");
}

#[test]
fn a_connection_without_upload_permission_keeps_nothing() {
    let mut phone = Phone::with_strava(None);
    phone.strava.scope = Some("read");
    let Err(DataError::Unavailable(why)) = phone.run("stravaConnect", &[]) else { panic!("connected") };
    assert!(why.contains("allow both"), "{why}");
    assert!(phone.strava.heard.is_empty(), "no code traded");
    assert!(phone.stored_tokens().is_none());
    assert!(!phone.strava_view().connected);
}

#[test]
fn a_build_without_credentials_has_no_strava() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.vana.strava.app = None;
    let v = phone.strava_view();
    assert!(!v.available && !v.connected);
    assert!(matches!(phone.run("stravaConnect", &[]), Err(DataError::Unavailable(_))));
    phone.near().pass();
    assert!(phone.strava.heard.is_empty());
}

#[test]
fn a_pass_uploads_each_ride_once_by_its_hash_and_marks_it_on_strava() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.near().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2);
    assert_eq!(phone.strava.count("GET /api/v3/uploads/"), 2);
    let fit16 = &phone.files[&crate::sync::ride_file(RIDE16)];
    let sha16 = strava::sha256(fit16);
    assert!(phone.strava.files.iter().any(|f| field(f, "external_id") == format!("{sha16}.fit") && f.windows(fit16.len()).any(|w| w == fit16.as_slice())));
    let book = phone.book();
    assert_eq!(book.names[RIDE16], sha16);
    assert!(book.on_strava(RIDE16) && book.on_strava(RIDE17));
    assert_eq!(book.athlete, Some(7));

    let v = phone.strava_view();
    assert_eq!(v.status, "2 rides on Strava");
    assert!(!v.busy);
    assert!(v.rides.contains(&"i0-16".to_string()) && v.rides.contains(&"f12-17".to_string()));
    assert!(v.rides.contains(&phone_id(RIDE16)));

    phone.relaunch();
    phone.vana.strava.app = Some(app());
    phone.ride_ends().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2, "nothing goes up twice, across a relaunch");
}

#[test]
fn an_upload_still_processing_is_polled_by_the_screen_until_its_activity_comes() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.processing = 1;
    phone.near().pass();
    let v = phone.strava_view();
    assert_eq!(v.status, "0 rides on Strava, 2 uploading");
    assert!(v.busy, "the screen moves the polls on");
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava_view().status, "2 rides on Strava");
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2);
    assert_eq!(phone.strava.count("GET /api/v3/uploads/"), 4);
    assert!(!phone.strava_view().busy);
}

#[test]
fn a_ride_strava_already_has_counts_as_uploaded_with_its_activity() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    let sha17 = strava::sha256(&phone.bike.rides[1].fit);
    phone.strava.activities.insert(format!("{sha17}.fit"), 123);
    phone.near().pass();
    assert_eq!(phone.book().rides[&sha17], Entry::Done { activity: Some(123) });
    assert_eq!(phone.strava_view().status, "2 rides on Strava");
}

#[test]
fn a_token_near_its_end_is_refreshed_first_and_the_rotated_one_kept() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + 60)));
    phone.near().pass();
    assert_eq!(phone.strava.heard[0], "POST /oauth/token");
    assert_eq!(phone.strava.count("POST /oauth/token"), 1);
    let t = phone.stored_tokens().unwrap();
    assert_eq!((t.access.as_str(), t.refresh.as_str(), t.athlete), ("a2", "r2", 7));
    assert!(phone.book().on_strava(RIDE17));
}

#[test]
fn a_refused_token_is_refreshed_once_then_the_connection_ends() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.access = "revoked-elsewhere".into();
    phone.near().pass();
    assert_eq!(phone.strava.count("POST /oauth/token"), 1, "refreshed once");
    assert!(phone.book().on_strava(RIDE17), "the refreshed token uploads");

    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.access = "revoked-elsewhere".into();
    phone.strava.refresh = "revoked-too".into();
    phone.near().pass();
    assert!(phone.stored_tokens().is_none(), "the tokens are forgotten");
    let v = phone.strava_view();
    assert!(!v.connected);
    assert_eq!(v.problem, "Strava ended the connection. Connect again.");
}

#[test]
fn strava_s_rate_limit_holds_every_upload_until_the_next_quarter_hour() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.refuse = vec![429];
    phone.near().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 1, "nothing more after the 429");
    assert!(phone.book().limited_until_ms > NOW_MS);
    assert!(!phone.strava_view().busy);
    phone.later(60_000.0).ride_ends().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 1, "still the same window");
    phone.later(900_000.0).ride_ends().pass();
    assert!(phone.book().on_strava(RIDE16) && phone.book().on_strava(RIDE17));
}

#[test]
fn an_offline_phone_uploads_with_the_next_sync() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.offline = true;
    let v = phone.near().pass();
    assert!(!v.failed, "Strava's trouble is not the bike computer's");
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 1, "one try, then the pass ends");
    assert!(matches!(phone.book().rides.values().next(), Some(Entry::Waiting(_))));
    phone.strava.offline = false;
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava_view().status, "1 ride on Strava, 1 to upload", "the ride that failed waits its backoff");
    phone.later(30_000.0).run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava_view().status, "2 rides on Strava");
}

#[test]
fn a_spent_read_budget_holds_the_polls_but_not_the_uploads() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.vana.strava.app = None;
    phone.near().pass();
    let mut m = phone.manifest();
    m.strava.for_athlete(tokens(NOW_S).athlete);
    while m.strava.can_read(NOW_MS) {
        m.strava.spend_read(NOW_MS);
    }
    m.strava.rides.insert("sha-polled".into(), Entry::Uploading { upload: 77, polls: 0, wait: None });
    phone.files.insert(crate::sync::MANIFEST.into(), m.bytes());
    phone.relaunch();
    phone.vana.strava.app = Some(app());
    phone.ride_ends().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2, "the rides go up");
    assert_eq!(phone.strava.count("GET /api/v3/uploads/"), 0, "no poll past the read budget");
    let book = phone.book();
    assert!(matches!(book.rides["sha-polled"], Entry::Uploading { upload: 77, .. }));
    assert!(!phone.strava_view().busy, "the polls wait for the budget: nothing for the screen");
}

#[test]
fn rides_strava_does_not_answer_back_off_and_the_screen_stops_asking() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.strava.offline = true;
    phone.near().pass();
    assert!(phone.strava_view().busy, "the other ride is still to try");
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2);
    assert!(!phone.strava_view().busy, "both wait out a backoff: the screen's task rests");
    for _ in 0..5 {
        phone.later(5_000.0).run("stravaSync", &[]).unwrap();
    }
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2, "nothing in the first 30 s");
    phone.later(5_000.0).device();
    assert!(phone.strava_view().busy);
    phone.run("stravaSync", &[]).unwrap();
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 4);
    assert!(!phone.strava_view().busy);
    phone.later(30_000.0).run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 4, "the second wait is a minute");
    phone.strava.offline = false;
    phone.later(30_000.0).run("stravaSync", &[]).unwrap();
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava_view().status, "2 rides on Strava");
}

#[test]
fn a_refresh_with_no_answer_waits_its_backoff_before_the_next() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + 60)));
    phone.strava.offline = true;
    phone.near().pass();
    assert_eq!(phone.strava.count("POST /oauth/token"), 1);
    assert!(!phone.strava_view().busy, "nothing to do until the refresh may go again");
    phone.later(5_000.0).run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava.count("POST /oauth/token"), 1);
    phone.strava.offline = false;
    phone.later(25_000.0).device();
    assert!(phone.strava_view().busy);
    phone.run("stravaSync", &[]).unwrap();
    assert_eq!(phone.strava.count("POST /oauth/token"), 2);
    assert_eq!(phone.stored_tokens().map(|t| t.refresh), Some("r2".into()));
}

#[test]
fn a_ride_whose_file_is_gone_is_never_read_again() {
    let mut phone = Phone::with_strava(None);
    phone.near().pass();
    phone.files.remove(&crate::sync::ride_file(RIDE16));
    phone.run("stravaConnect", &[]).unwrap();
    phone.run("stravaSync", &[]).unwrap();
    let book = phone.book();
    assert!(book.on_strava(RIDE17));
    assert_eq!(book.gone, [RIDE16.to_string()].into());
    assert!(book.next(&[RIDE16, RIDE17], &HashSet::new(), NOW_MS).is_none());
    let v = phone.strava_view();
    assert_eq!(v.status, "1 ride on Strava");
    assert!(!v.busy, "nothing left to move on");
}

#[test]
fn disconnecting_tells_strava_and_forgets_the_tokens_but_not_what_went_up() {
    let mut phone = Phone::with_strava(Some(tokens(NOW_S + SIX_HOURS)));
    phone.near().pass();
    let Ok(Answer::Now(_)) = phone.run("stravaDisconnect", &[Value::str("")]) else { panic!("did not disconnect") };
    assert_eq!(phone.strava.heard.last().unwrap(), "POST /oauth/deauthorize");
    assert!(phone.stored_tokens().is_none());
    let v = phone.strava_view();
    assert!(!v.connected && v.problem.is_empty());
    assert_eq!(v.rides.len(), 4, "the rides stay marked");
    phone.ride_ends().pass();
    assert_eq!(phone.strava.count("POST /api/v3/uploads"), 2, "nothing goes up while disconnected");
}
