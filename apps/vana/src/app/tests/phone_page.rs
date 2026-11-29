use super::phone::{Phone, Radio2, Transport, attach, saved_ride};
use super::presentation::Screen;
use super::*;
use crate::app::navigation::To;
use crate::app::phone::page::{TICK_MS, WINDOW_MS};
use crate::compose::builtin::ScreenId;
use crate::compose::input::OnPage;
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

/// A pass half a second on: VANA reads an idle link with no bond that
/// often.
fn pass(phone: &mut Phone, screen: &mut Screen) {
    phone.now += 500;
    phone.runtime.tick_phone_page(phone.now);
    phone.step();
    phone.runtime.save_pairing(&mut screen.shell);
}

fn paired(phone: &mut Phone) -> String {
    let mut reply = String::new();
    phone.runtime.write_paired(&mut reply).unwrap();
    reply
}

/// The device confirms the digits, the phone holds the link bonded and the
/// device hands VANA the bond, as `main` does each pass.
fn bond(phone: &mut Phone, screen: &mut Screen, bond: Bond) {
    phone.transport.link = CONFIRMING;
    pass(phone, screen);
    phone.runtime.bonded(bond);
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

    phone.runtime.open_phone_page(phone.now);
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

    phone.runtime.bonded(NEW);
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

/// The digits take over whatever the rider looks at, and the screen comes
/// back after them: at once when the pairing fails, after the tick, or at
/// a key, when it bonds.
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
fn pair_new_opens_the_window_and_back_the_timeout_and_another_page_shut_it() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    bond(&mut phone, &mut screen, OLD);
    phone.now += TICK_MS;
    pass(&mut phone, &mut screen);

    enum Leave {
        Back,
        Timeout,
        ToSensors,
    }
    for leave in [Leave::Back, Leave::Timeout, Leave::ToSensors] {
        phone.runtime.open_phone_page(phone.now);
        assert_eq!(phone.runtime.screen_id(), ScreenId::PhonePaired);
        assert!(!phone.runtime.phone().pairable);
        phone.runtime.phone_page_act(OnPage::Pair, phone.now);
        assert_eq!(phone.runtime.screen_id(), ScreenId::PhoneWindow, "Pair new");
        assert!(phone.runtime.phone().pairable, "the window opens");
        pass(&mut phone, &mut screen);
        assert_eq!(
            phone.transport.listening,
            Listen::Bluetooth,
            "the old phone is served"
        );
        let left_to = match leave {
            Leave::Back => {
                phone.runtime.phone_page_act(OnPage::Back, phone.now);
                Page::Home
            }
            Leave::Timeout => {
                phone.now += WINDOW_MS;
                Page::Home
            }
            Leave::ToSensors => {
                phone.runtime.navigation.go(To::Page(Page::Sensors));
                Page::Sensors
            }
        };
        pass(&mut phone, &mut screen);
        assert_eq!(phone.runtime.navigation.page(), left_to);
        assert!(!phone.runtime.phone().pairable, "the window shut");
        assert_eq!(screen.shell.settings.bond, Some(OLD));
    }

    phone.runtime.open_phone_page(phone.now);
    phone.runtime.phone_page_act(OnPage::Pair, phone.now);
    bond(&mut phone, &mut screen, NEW);
    assert_eq!(screen.shell.settings.bond, Some(NEW), "one phone at a time");
}

#[test]
fn forget_deletes_the_bond_and_opens_the_window() {
    let mut journal = Journal::erased();
    let (mut runtime, _, now) = saved_ride(&mut journal);
    let mut screen = Screen::saving();
    let mut phone = phone(&mut runtime, &mut journal, now);
    assert!(screen.shell.save_bond(Some(OLD)));
    pass(&mut phone, &mut screen);
    phone.runtime.open_phone_page(phone.now);
    phone.runtime.phone_page_act(OnPage::Forget, phone.now);
    assert_eq!(phone.runtime.screen_id(), ScreenId::ForgetPhone);
    phone
        .runtime
        .phone_page_act(OnPage::Answer(true), phone.now);
    pass(&mut phone, &mut screen);
    assert_eq!(screen.shell.settings.bond, None);
    assert_eq!(phone.runtime.navigation.page(), Page::Home);
    assert!(phone.runtime.phone().pairable);
    pass(&mut phone, &mut screen);
    assert_eq!(phone.transport.listening, Listen::Off, "nothing is served");
}
