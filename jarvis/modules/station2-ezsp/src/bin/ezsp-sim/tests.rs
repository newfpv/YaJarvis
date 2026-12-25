use super::*;
use jarvis_station2_ezsp::Error;
use std::time::Duration;
use zigbee_ash::Frame;

fn setup(now: Instant) -> (Driver, Emulator) {
    let (host, ncp) = Emulator::pair(now);
    (Driver::start(host, now).unwrap(), ncp)
}

fn exchange(driver: &mut Driver, ncp: &mut Emulator, step: usize, now: Instant) -> Vec<Event> {
    let (command, response) = SESSION[step];
    assert_eq!(ncp.commands(driver, now), [command]);
    ncp.link.send(response.to_vec(), now).unwrap();
    ncp.deliver(driver, now)
}

#[test]
fn station2_session() {
    assert_eq!(
        simulate(),
        [
            Event::Version {
                protocol: 8,
                stack: 0x6a00
            },
            Event::Xncp {
                manufacturer: 0x5941,
                version: 1
            },
            Event::NetworkState(2),
            Event::Network {
                node_type: 1,
                channel: 15
            },
        ]
    );
}

#[test]
fn no_automatic_reset_on_disconnected_or_used_link() {
    let now = Instant::now();
    let disconnected = Connection::new(Role::Host, Default::default());
    assert!(matches!(Driver::start(disconnected, now), Err(Error::Link)));
    let (mut link, _) = Emulator::pair(now);
    link.send(SESSION[0].0.to_vec(), now).unwrap();
    assert!(matches!(Driver::start(link, now), Err(Error::Link)));
}

// Контрольные векторы посчитаны отдельно от zigbee-ash, включая CRC-16/CCITT.
const VERSION_TX: &[u8] = &[0, 0x42, 0x21, 0xa8, 0x5c, 0x2c, 0xa0, 0x7e];
const VERSION_RX: &[u8] = &[
    1, 0x42, 0xa1, 0xa8, 0x5c, 0x28, 0x15, 0xd8, 0xe4, 0xbe, 0x7e,
];

#[test]
fn crc_error_then_fragmented_version_and_duplicate() {
    let now = Instant::now();
    let (mut driver, _) = setup(now);
    assert_eq!(driver.transmit().as_deref(), Some(VERSION_TX));
    let mut bad = VERSION_RX.to_vec();
    bad[4] ^= 1;
    assert!(driver.advance(&bad, now).unwrap().is_empty());
    assert_eq!(
        driver.transmit().unwrap(),
        Frame::Nak {
            ack_num: 0,
            not_ready: false
        }
        .encode()
    );
    for byte in &VERSION_RX[..10] {
        assert!(driver.advance(&[*byte], now).unwrap().is_empty());
    }
    assert_eq!(
        driver.advance(&[0x7e], now).unwrap(),
        [Event::Version {
            protocol: 8,
            stack: 0x6a00
        }]
    );
    let duplicate = Frame::Data {
        frm_num: 0,
        ack_num: 1,
        re_tx: true,
        payload: SESSION[0].1.to_vec(),
    };
    assert!(driver.advance(&duplicate.encode(), now).unwrap().is_empty());
}

#[test]
fn no_network_never_starts_one() {
    let now = Instant::now();
    for state in [0, 1, 3, 4, 5, 6] {
        let (mut driver, mut ncp) = setup(now);
        exchange(&mut driver, &mut ncp, 0, now);
        exchange(&mut driver, &mut ncp, 1, now);
        assert_eq!(ncp.commands(&mut driver, now), [SESSION[2].0]);
        ncp.link
            .send(vec![2, 0x80, 1, 0x18, 0, state], now)
            .unwrap();
        assert_eq!(ncp.deliver(&mut driver, now), [Event::NetworkState(state)]);
        assert!(driver.ready());
        assert!(ncp.commands(&mut driver, now).is_empty());
    }
}

#[test]
fn callbacks_do_not_consume_the_response_even_at_frame_wrap() {
    let now = Instant::now();
    let (mut driver, mut ncp) = setup(now);
    exchange(&mut driver, &mut ncp, 0, now);
    assert_eq!(ncp.commands(&mut driver, now), [SESSION[1].0]);
    for _ in 0..9 {
        ncp.link.send(vec![1, 0x90, 1, 0x19, 0, 0x90], now).unwrap();
        assert_eq!(ncp.deliver(&mut driver, now), [Event::StackStatus(0x90)]);
        assert!(ncp.commands(&mut driver, now).is_empty());
    }
    let incoming = vec![
        0x7e, 0x90, 1, 0x45, 0, 0, // заголовок и тип сообщения
        4, 1, 6, 0, 1, 1, 0, 0, 0, 0, 3, // APS
        177, 0xd6, 0, 0, 0xff, 0xff, 3, 0x7d, 0x7e, 0x11,
    ];
    ncp.link.send(incoming, now).unwrap();
    ncp.link.send(SESSION[1].1.to_vec(), now).unwrap();
    assert_eq!(
        ncp.deliver(&mut driver, now),
        [
            Event::Incoming {
                profile: 0x0104,
                cluster: 6,
                lqi: 177,
                rssi: -42
            },
            Event::Xncp {
                manufacturer: 0x5941,
                version: 1
            },
        ]
    );
    assert_eq!(ncp.commands(&mut driver, now), [SESSION[2].0]);
}

#[test]
fn invalid_or_incompatible_reply_stops_without_more_commands() {
    let now = Instant::now();
    for (payload, error) in [
        (
            vec![0, 0x80, 0, 13, 2, 0, 0x74],
            Error::IncompatibleVersion {
                protocol: 13,
                stack_type: 2,
            },
        ),
        (
            vec![0, 0x80, 0, 8, 1, 0, 0x6a],
            Error::IncompatibleVersion {
                protocol: 8,
                stack_type: 1,
            },
        ),
        (vec![0, 0x80, 0, 8, 2], Error::Malformed),
        (vec![0, 0x82, 0, 8, 2, 0, 0x6a], Error::Malformed),
        (vec![0, 0x81, 0, 8, 2, 0, 0x6a], Error::Malformed),
        (vec![0, 0, 0, 8], Error::Malformed),
        (vec![1, 0x80, 0, 8, 2, 0, 0x6a], Error::UnexpectedResponse),
        (vec![0, 0x80, 0x18, 2], Error::UnexpectedResponse),
        (
            vec![0, 0x80, 0x58, 0x31],
            Error::Rejected {
                command: 0,
                status: 0x31,
            },
        ),
    ] {
        let (mut driver, _) = setup(now);
        driver.transmit().unwrap();
        let frame = Frame::Data {
            frm_num: 0,
            ack_num: 1,
            re_tx: false,
            payload,
        };
        assert_eq!(driver.advance(&frame.encode(), now), Err(error));
        assert_eq!(driver.advance(VERSION_RX, now), Err(Error::Stopped));
        assert!(!driver.ready());
        assert!(driver.transmit().is_none());
    }
}

#[test]
fn ack_is_not_an_ezsp_response() {
    let now = Instant::now();
    let (mut driver, _) = setup(now);
    driver.transmit().unwrap();
    let ack = Frame::Ack {
        ack_num: 1,
        not_ready: false,
    };
    assert!(driver.advance(&ack.encode(), now).unwrap().is_empty());
    assert_eq!(
        driver.advance(&[], now + Duration::from_secs(5)),
        Err(Error::Timeout)
    );
    assert!(driver.transmit().is_none());
}

#[test]
fn unexpected_restart_ends_the_session() {
    let now = Instant::now();
    let (mut driver, _) = setup(now);
    let restart = Frame::RstAck {
        version: 2,
        code: 2,
    };
    assert_eq!(driver.advance(&restart.encode(), now), Err(Error::Link));
    assert!(driver.transmit().is_none());
}

#[test]
fn malformed_extended_replies_and_ncp_errors_are_terminal() {
    let now = Instant::now();
    let mut invalid_channel = SESSION[3].1.to_vec();
    invalid_channel[18] = 27;
    for (step, payload, expected) in [
        (
            1,
            vec![1, 0x80, 1, 0x13, 0, 0xb5],
            Error::Rejected {
                command: 0x13,
                status: 0xb5,
            },
        ),
        (1, vec![1, 0x80, 1, 0x13, 0, 0, 1], Error::Malformed),
        (
            1,
            vec![1, 0x80, 2, 0x13, 0, 0, 0x41, 0x59, 1, 0],
            Error::Malformed,
        ),
        (2, vec![2, 0x80, 1, 0x18, 0, 255], Error::Malformed),
        (2, vec![2, 0xa0, 1, 0x18, 0, 2], Error::Malformed),
        (
            3,
            vec![3, 0x80, 1, 0x28, 0, 0x93],
            Error::Rejected {
                command: 0x28,
                status: 0x93,
            },
        ),
        (3, invalid_channel, Error::Malformed),
    ] {
        let (mut driver, mut ncp) = setup(now);
        for i in 0..step {
            exchange(&mut driver, &mut ncp, i, now);
        }
        assert_eq!(ncp.commands(&mut driver, now), [SESSION[step].0]);
        let reply = Frame::Data {
            frm_num: step as u8,
            ack_num: step as u8 + 1,
            re_tx: false,
            payload,
        };
        assert_eq!(driver.advance(&reply.encode(), now), Err(expected));
        assert!(driver.transmit().is_none());
    }
}

#[test]
fn not_joined_overrides_plausible_network_parameters() {
    // В образе Станции 2 поля параметров сериализуются даже при ошибке.
    // Имитируем потерю сети между networkState и getNetworkParameters.
    let now = Instant::now();
    let (mut driver, mut ncp) = setup(now);
    for step in 0..3 {
        exchange(&mut driver, &mut ncp, step, now);
    }
    assert_eq!(ncp.commands(&mut driver, now), [SESSION[3].0]);
    let mut payload = SESSION[3].1.to_vec();
    payload[5] = 0x93;
    let reply = Frame::Data {
        frm_num: 3,
        ack_num: 4,
        re_tx: false,
        payload,
    };
    assert_eq!(
        driver.advance(&reply.encode(), now),
        Err(Error::Rejected {
            command: 0x28,
            status: 0x93,
        })
    );
    assert!(!driver.ready());
    assert!(driver.transmit().is_none());
}

#[test]
fn lost_ack_only_retries_the_original_query() {
    let now = Instant::now();
    let (mut driver, _) = setup(now);
    assert_eq!(driver.transmit().as_deref(), Some(VERSION_TX));
    driver.advance(&[], now + Duration::from_secs(1)).unwrap();
    let repeat = Frame::Data {
        frm_num: 0,
        re_tx: true,
        ack_num: 0,
        payload: SESSION[0].0.to_vec(),
    };
    assert_eq!(driver.transmit().unwrap(), repeat.encode());
    assert!(driver.transmit().is_none());
}
