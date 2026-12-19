use super::phone::{Phone, Radio2, Transport, attach, saved_ride};
use super::presentation::Screen;
use super::*;
use crate::app::navigation::To;
use crate::app::phone::page::TICK_MS;
use crate::compose::builtin::ScreenId;
use crate::compose::input::OnPage;
use crate::screens::phone::Shown;
use crate::screens::sheet::PhoneRow;
use crate::screens::workout::Page;
use device_api::server::{Bond, Listen, PhoneLink};
use std::string::String;

const OLD: Bond = Bond([0x5a; Bond::BYTES]);
const NEW: Bond = Bond([0xa5; Bond::BYTES]);
const CONFIRMING: PhoneLink = PhoneLink::Confirming { digits: 42_917 };

fn phone<'a>(runtime: &'a mut Runtime, journal: &'a mut Journal, now: u64) -> Phone<'a> {
    attach(runtime);
    let mut transport = Transport::default();
    transport.link = PhoneLink::Advertising;
    let mut phone = Phone {
        runtime,
        journal,
        transport,
        radio: Radio2::default(),
        now,
    };
    phone.step();
    phone
}

fn pass(phone: &mut Phone, screen: &mut Screen) {
    phone.now += 500;
    phone.runtime.tick_phone_page();
    phone.step();
    let takeover = phone.runtime.pairing_takeover().is_some();
    screen.shell.hold_full_light(takeover);
    phone.runtime.save_bond(&mut screen.shell);
}

fn paired(phone: &mut Phone) -> String {
    let mut reply = String::new();
    phone.runtime.write_bond(&mut reply).unwrap();
    reply
}

fn bond(phone: &mut Phone, screen: &mut Screen, bond: Bond) {
    phone.transport.link = CONFIRMING;
    pass(phone, screen);
    phone.transport.bond = Some(bond);
    phone.transport.link = PhoneLink::Connected;
    pass(phone, screen);
}

#[test]
fn unpaired_the_window_is_open_and_the_page_shows_the_digits_then_saves_the_bond() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    assert!(
        phone.runtime.phone().pairable,
        "no bond, the window is open"
    );
    assert_eq!(phone.transport.listening, Listen::Off, "nothing is served");

    phone.runtime.open_phone_page();
    assert_eq!(phone.runtime.navigation.page(), Page::Phone);
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneWindow);

    phone.transport.link = CONFIRMING;
    pass(&mut phone, &mut screen);
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneDigits);
    assert!(screen.shell.full_light(), "the digits show at full light");
    assert_eq!(
        paired(&mut phone),
        " paired=none link=confirming digits=042917"
    );

    phone.transport.bond = Some(NEW);
    phone.transport.link = PhoneLink::Connected;
    pass(&mut phone, &mut screen);
    assert_eq!(screen.shell.settings.bond, Some(NEW));
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneDone);
    assert_eq!(
        phone.runtime.navigation.page(),
        Page::Home,
        "the page closed"
    );
    assert!(!phone.runtime.phone().pairable, "bonded, the window shuts");
    assert_eq!(paired(&mut phone), " paired=yes link=connected");

    phone.now += TICK_MS;
    pass(&mut phone, &mut screen);
    assert_eq!(phone.runtime.screen_id(), ScreenId::Home, "the tick closes");
    assert!(!screen.shell.full_light());
    assert_eq!(phone.transport.listening, Listen::Bluetooth);
    assert_eq!(phone.runtime.phone_row(), PhoneRow::Connected);
}

#[test]
fn a_pairing_takes_over_any_screen_and_gives_it_back() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    phone.runtime.navigation.go(To::Page(Page::Sensors));
    let sensors = phone.runtime.screen_id();

    phone.transport.link = CONFIRMING;
    pass(&mut phone, &mut screen);
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneDigits);
    assert_eq!(phone.runtime.navigation.page(), Page::Sensors);
    phone.transport.link = PhoneLink::Advertising;
    pass(&mut phone, &mut screen);
    assert_eq!(phone.runtime.screen_id(), sensors, "the pairing failed");
    assert_eq!(screen.shell.settings.bond, None);

    bond(&mut phone, &mut screen, NEW);
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneDone);
    assert_eq!(phone.runtime.navigation.page(), Page::Sensors);
    phone.runtime.pairing_key();
    assert_eq!(phone.runtime.screen_id(), sensors, "a key closes the tick");
    assert_eq!(screen.shell.settings.bond, Some(NEW));
}

#[test]
fn bonded_the_window_stays_shut_until_forget() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    bond(&mut phone, &mut screen, OLD);
    phone.now += TICK_MS;
    pass(&mut phone, &mut screen);
    phone.runtime.open_phone_page();
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhonePaired);
    assert!(!phone.runtime.phone().pairable, "a bond shuts the window");
    phone.runtime.phone_page_act(OnPage::Forget);
    phone.runtime.phone_page_act(OnPage::Answer(true));
    pass(&mut phone, &mut screen);
    assert!(
        phone.runtime.phone().pairable,
        "forgotten, the window opens"
    );
    bond(&mut phone, &mut screen, NEW);
    assert_eq!(screen.shell.settings.bond, Some(NEW), "one phone at a time");
}

/// A press as a rider makes it, half a second after the last.
fn button(phone: &mut Phone, role: Role) {
    phone.now += 500;
    let now = phone.now;
    phone
        .runtime
        .input_received(press(role), now, now, &mut Radio::new());
}

/// Without touch, the swipe-down sheet is out of reach: PROFILE's PHONE row
/// opens the page, and Forget unpairs with the buttons alone.
#[test]
fn profile_s_phone_row_forgets_the_phone_with_buttons_alone() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    bond(&mut phone, &mut screen, OLD);
    phone.now += TICK_MS;
    pass(&mut phone, &mut screen);
    assert!(!phone.runtime.phone().pairable, "a bond shuts the window");

    phone.runtime.navigation.go(To::Page(Page::Home));
    phone.runtime.compose_shown();
    button(&mut phone, Role::Move);
    button(&mut phone, Role::Act);
    assert_eq!(phone.runtime.navigation.page(), Page::Profile);
    let shown = phone.runtime.profile_shown();
    assert_eq!(shown.phone, PhoneRow::Connected);
    let mut said = vana_draw::text::Text::<12>::new();
    shown.write(crate::screens::profile::Field::Phone, &mut said);
    assert_eq!(said.as_str(), "CONNECTED");
    for _ in 0..3 {
        button(&mut phone, Role::Move);
    }
    button(&mut phone, Role::Act);
    assert_eq!(phone.runtime.navigation.page(), Page::Phone);
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhonePaired);

    button(&mut phone, Role::Act);
    assert_eq!(phone.runtime.screen_id(), ScreenId::ForgetPhone);
    button(&mut phone, Role::Act);
    pass(&mut phone, &mut screen);
    assert_eq!(screen.shell.settings.bond, None, "forgotten and saved");
    assert!(phone.runtime.phone().pairable, "the window opens again");
    assert_eq!(phone.runtime.phone_row(), PhoneRow::NotPaired);
    bond(&mut phone, &mut screen, NEW);
    assert_eq!(screen.shell.settings.bond, Some(NEW), "a new phone pairs");
}

#[test]
fn forget_deletes_the_bond_and_opens_the_window() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    assert!(screen.shell.save_bond(Some(OLD)));
    pass(&mut phone, &mut screen);
    phone.runtime.open_phone_page();
    phone.runtime.phone_page_act(OnPage::Forget);
    assert_eq!(phone.runtime.screen_id(), ScreenId::ForgetPhone);
    phone.runtime.phone_page_act(OnPage::Answer(true));
    pass(&mut phone, &mut screen);
    assert_eq!(screen.shell.settings.bond, None);
    assert_eq!(phone.runtime.navigation.page(), Page::Home);
    assert!(phone.runtime.phone().pairable);
    pass(&mut phone, &mut screen);
    assert_eq!(phone.transport.listening, Listen::Off, "nothing is served");
}

#[test]
fn foreign_settings_keep_the_window_shut_and_the_page_says_so() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    screen.shell.settings_source = firmware_shell::preferences::Source::Foreign;
    let mut phone = phone(&mut runtime, &mut journal, now);
    pass(&mut phone, &mut screen);
    assert!(
        !phone.runtime.phone().pairable,
        "no bond would be saved, so none is made"
    );
    phone.runtime.open_phone_page();
    assert_eq!(phone.runtime.phone_shown(), Some(Shown::Foreign));
    assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneWindow);
    assert_eq!(
        paired(&mut phone),
        " paired=none link=advertising settings=foreign"
    );
}
