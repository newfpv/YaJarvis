//! Порт с независимыми контрольными кадрами EZSP v8. Адреса и сеть вымышленные.
use jarvis_station2_ezsp::session::{Session, Update};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use zigbee_ash::{Decoder, Frame};

#[derive(Default)]
struct Module {
    bytes: VecDeque<u8>,
    requests: Vec<Vec<u8>>,
    rx: u8,
    resets: u8,
    profile: u8,
    down: bool,
    no_network: bool,
    blank: bool,
    previous_channel: Option<u8>,
    unjoined_id: Option<u16>,
    change_at_read: Option<usize>,
    stale_role: bool,
    stale_pan: bool,
    busy: bool,
    has_node_id: bool,
    unexpected_up: bool,
    unexpected_event: bool,
    security_error: u8,
    form_error: u8,
    wrong_pan: bool,
    formed: Option<Vec<u8>>,
    insecure: bool,
    init_error: u8,
    endpoint_status: u8,
    delivery: u8,
    omit_delivery: bool,
    permit_status: u8,
    reject_first_close: bool,
    policy: u8,
    transient_timeout: u16,
    request_policy: u8,
    reject_first_restore: bool,
    ignore_policy_change: bool,
    child: bool,
    another_child: bool,
    verify_status: Option<u8>,
    join_decision: Option<u8>,
    leave_case: u8,
    incoming_suffix: &'static [u8],
}

impl Module {
    fn push(&mut self, data: Vec<u8>) {
        self.bytes.extend(
            Frame::Data {
                frm_num: self.rx % 8,
                ack_num: (self.requests.len() % 8) as u8,
                re_tx: false,
                payload: data,
            }
            .encode(),
        );
        self.rx = self.rx.wrapping_add(1)
    }
    fn respond(&mut self, data: Vec<u8>) {
        assert_eq!(data[0], self.requests.len() as u8);
        self.requests.push(data.clone());
        let seq = data[0];
        let mut reply = vec![seq, 0x80, 1, data[3], 0];
        let params = match &data[1..] {
            [0, 0, 8] => {
                self.push(vec![0, 128, 0, 8, 2, 0, 106]);
                return;
            }
            [0, 1, 0x13, 0] => vec![0, 0x41, 0x59, 1, 0],
            [0, 1, 0x18, 0] if self.blank && self.formed.is_none() => {
                vec![if seq != 2 && self.busy { 1 } else { 0 }]
            }
            [0, 1, 0x18, 0] => vec![if seq == 2 { 0 } else { 2 }],
            [0, 1, 0x52, 0, 12] => vec![0, self.profile, 0],
            [0, 1, 0x53, 0, 12, 2, 0] => {
                assert_eq!(self.profile, 0);
                self.profile = 2;
                vec![0]
            }
            [0, 1, 0x52, 0, 13] => vec![0, if self.insecure { 0 } else { 5 }, 0],
            [0, 1, 0x28, 0] if self.blank => {
                let mut p = vec![0; 22];
                if let Some(params) = &self.formed {
                    p[1] = 1;
                    p[2..].copy_from_slice(params);
                    p[10] ^= u8::from(self.wrong_pan);
                } else {
                    p[0] = 0x93;
                    p[1] = u8::from(self.stale_role);
                    if let Some(channel) = self.previous_channel {
                        p[2..10].copy_from_slice(&1234u64.to_le_bytes());
                        p[13] = channel;
                    }
                    if self.change_at_read
                        == Some(self.requests.iter().filter(|r| r[3] == 0x28).count())
                    {
                        p[12] ^= 1;
                    }
                    if self.stale_pan && self.requests.iter().any(|r| r[3] == 0x17) {
                        p[2] = 1;
                    }
                }
                p
            }
            [0, 1, 0x27, 0] => {
                if self.has_node_id || self.formed.is_some() {
                    vec![0, 0]
                } else {
                    self.unjoined_id.unwrap_or(0xffff).to_le_bytes().to_vec()
                }
            }
            [0, 1, 0x68, 0, security @ ..] => {
                assert!(self.blank && self.formed.is_none());
                assert_eq!(security.len(), 43);
                assert!(security[..2] == [4, 11]);
                assert!(security[2..18] == zigbee_primitives::Key::ZIGBEE_ALLIANCE_09.0);
                assert!(security[18..34] != [0; 16] && security[18..34] != security[2..18]);
                assert!(security[34..] == [0; 9]);
                vec![self.security_error]
            }
            [0, 1, 0x1e, 0, params @ ..] => {
                assert!(self.blank && self.formed.is_none());
                assert_eq!(params.len(), 20);
                assert_ne!(params[..8], [0; 8]);
                assert_ne!(params[8..10], [255; 2]);
                assert_eq!(params[11], 15);
                assert_eq!(params[16..], (1u32 << 15).to_le_bytes());
                if self.form_error == 0 {
                    self.formed = Some(params.to_vec());
                    self.push(vec![42, 0x90, 1, 0x19, 0, 0x90]);
                }
                vec![self.form_error]
            }
            [0, 1, 0x28, 0] => {
                let mut p = vec![0; 22];
                p[1] = 1;
                p[13] = 19;
                if self.profile != 2 || self.no_network {
                    p[0] = 0x93
                }
                p
            }
            [0, 1, 2, 0, 1, 4, 1, 5, 0, 0, inputs, outputs, clusters @ ..] => {
                assert!(!self.requests.iter().any(|r| r[3] == 0x17));
                assert_eq!(clusters.len(), 2 * usize::from(inputs + outputs));
                let clients = &clusters[2 * usize::from(*inputs)..];
                for cluster in [[0, 0], [2, 4], [5, 4]] {
                    assert!(clients.as_chunks::<2>().0.contains(&cluster));
                }
                vec![self.endpoint_status]
            }
            [0, 1, 0x17, 0, 0, 0] => {
                assert_eq!(self.profile, 2);
                assert!(!self.no_network && !self.insecure);
                assert_eq!(self.requests.iter().filter(|v| v[3] == 0x17).count(), 1);
                if self.init_error == 0 || self.unexpected_up {
                    self.push(vec![42, 0x90, 1, 0x19, 0, 0x90]);
                }
                if self.unexpected_event {
                    self.push(vec![42, 0x90, 1, 0x19, 0, 0x9d]);
                }
                vec![self.init_error]
            }
            [0, 1, 0x26, 0] => vec![8, 7, 6, 5, 4, 3, 2, 1],
            [0, 1, 0x56, 0, 0] => vec![0, self.policy],
            [0, 1, 0x56, 0, 5] => vec![0, self.request_policy],
            [0, 1, 0x55, 0, 5, 0x50] if self.reject_first_restore => {
                self.reject_first_restore = false;
                vec![1]
            }
            [0, 1, 0x55, 0, 5, p @ (0x50 | 0x52)] => {
                self.request_policy = *p;
                vec![0]
            }
            [0, 1, 0x52, 0, 0x36] => {
                let [lo, hi] = self.transient_timeout.to_le_bytes();
                vec![0, lo, hi]
            }
            [0, 1, 0xaf, 0, 9, 7, 6, 5, 4, 3, 2, 1, key @ ..] => {
                assert!(key == zigbee_primitives::Key::ZIGBEE_ALLIANCE_09.0);
                vec![0]
            }
            [0, 1, 0x55, 0, 0, value] => {
                if self.blank {
                    assert_eq!((self.policy, *value), (3, 1));
                } else {
                    assert_eq!(self.policy ^ value, 1);
                }
                if !self.ignore_policy_change {
                    self.policy = *value;
                }
                vec![0]
            }
            [0, 1, 0x22, 0, 1 | 90 | 180] => {
                if let Some(status) = self.verify_status {
                    self.push(vec![44, 0x90, 1, 0x9b, 0, 9, 7, 6, 5, 4, 3, 2, 1, status]);
                }
                if self.child {
                    self.push(vec![
                        44, 0x90, 1, 0x23, 0, 0, 1, 0x34, 0x12, 9, 7, 6, 5, 4, 3, 2, 1, 3,
                    ]);
                }
                if self.another_child {
                    self.push(vec![
                        45, 0x90, 1, 0x23, 0, 1, 1, 0x35, 0x12, 10, 7, 6, 5, 4, 3, 2, 1, 3,
                    ]);
                }
                if let Some(decision) = self.join_decision {
                    self.push(vec![
                        45, 0x90, 1, 0x24, 0, 0x34, 0x12, 8, 7, 6, 5, 4, 3, 2, 1, 1, decision, 0, 0,
                    ]);
                }
                vec![self.permit_status]
            }
            [0, 1, 0x22, 0, 0] if self.reject_first_close => {
                self.reject_first_close = false;
                vec![1]
            }
            [0, 1, 0x22, 0, 0] => {
                self.push(vec![46, 0x90, 1, 0x19, 0, 0x9d]);
                vec![0]
            }
            [0, 1, 0x61, 0, 0x34, 0x12] => vec![0, 8, 7, 6, 5, 4, 3, 2, 1],
            [0, 1, 0x34, 0, 0, 0x34, 0x12, ..] => {
                let mut ack = vec![43, 0x90, 1, 0x3f, 0];
                ack.extend_from_slice(&data[5..20]);
                ack.extend([self.delivery, 0]);
                if !self.omit_delivery {
                    self.push(ack);
                }
                if data[10] == 0x34 && data[8] == 0 {
                    assert_eq!(&data[8..14], &[0, 0, 0x34, 0, 0, 0]);
                    assert_eq!(&data[20..], &[10, seq, 9, 7, 6, 5, 4, 3, 2, 1, 0]);
                    match self.leave_case {
                        1 => self.push(vec![
                            47, 0x90, 1, 0x24, 0, 0x34, 0x12, 9, 7, 6, 5, 4, 3, 2, 1, 2, 0, 0, 0,
                        ]),
                        2 => {
                            self.push(vec![
                                48, 0x90, 1, 0x23, 0, 0, 0, 0x34, 0x12, 9, 7, 6, 5, 4, 3, 2, 1, 3,
                            ]);
                            self.incoming(0, 0x8034, &[seq, 0]);
                        }
                        3 => self.incoming(0, 0x8034, &[seq, 0x84]),
                        _ => {
                            self.push(vec![
                                47, 0x90, 1, 0x24, 0, 0x35, 0x12, 10, 7, 6, 5, 4, 3, 2, 1, 2, 0, 0,
                                0,
                            ]);
                            self.incoming(0, 0x8034, &[seq, 0]);
                        }
                    }
                } else if data[10] == 5 && data[8] == 0 {
                    self.incoming(0, 0x8005, &[data[21], 0, 0x34, 0x12, 1, 1]);
                } else {
                    assert_eq!(&data[8..14], &[4, 1, 6, 0, 1, 1]);
                    assert_eq!(&data[20..], &[3, 0x11, 2, 1]);
                    self.incoming(0x104, 6, &[0x18, 3, 10, 0, 0, 16, 1]);
                }
                vec![0, 1]
            }
            _ => panic!(
                "Лишняя команда или неверные параметры EZSP 0x{:02x}",
                data[3]
            ),
        };
        reply.extend(params);
        self.push(reply);
        if data[3] == 0x26 && self.down {
            self.push(vec![0, 0x90, 1, 0x19, 0, 0x91]);
        }
    }
    fn incoming(&mut self, profile: u16, cluster: u16, payload: &[u8]) {
        let mut m = vec![44, 0x90, 1, 0x45, 0, 0];
        m.extend(profile.to_le_bytes());
        m.extend(cluster.to_le_bytes());
        m.extend([
            1,
            1,
            0,
            0,
            0,
            0,
            1,
            200,
            0xc0,
            0x34,
            0x12,
            255,
            255,
            payload.len() as u8,
        ]);
        m.extend(payload);
        m.extend_from_slice(self.incoming_suffix);
        self.push(m);
    }
}
impl Write for Module {
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let mut decoder = Decoder::new();
        for byte in b {
            if let Some(frame) = decoder.push(*byte) {
                match frame.unwrap() {
                    Frame::Rst => {
                        self.resets += 1;
                        assert_eq!(self.resets, 1);
                        self.bytes.extend(
                            Frame::RstAck {
                                version: 2,
                                code: 11,
                            }
                            .encode(),
                        )
                    }
                    Frame::Ack { .. } => {}
                    Frame::Data {
                        payload,
                        re_tx: false,
                        ..
                    } => self.respond(payload),
                    _ => panic!("Лишний кадр ASH"),
                }
            }
        }
        Ok(b.len())
    }
}
impl Read for Module {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.bytes.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let n = self.bytes.len().min(b.len()).min(5);
        for x in &mut b[..n] {
            *x = self.bytes.pop_front().unwrap();
        }
        Ok(n)
    }
}

#[test]
fn leave_requires_confirmation_for_the_selected_device() {
    for leave_case in [1, 2, 3, 4] {
        let mut m = Module {
            leave_case,
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        assert!(s.leave(0x1234, s.ieee).is_err());
        assert!(s.leave(0x1234, 0).is_err());
        let result = s.leave(0x1234, 0x0102030405060709);
        match leave_case {
            1 | 2 => result.unwrap(),
            3 => assert!(result.unwrap_err().contains("0x84")),
            _ => assert!(result.unwrap_err().contains("не подтверждён")),
        }
        assert!(!s.failed());
        drop(s);
        assert_eq!(m.requests.iter().filter(|r| r[3] == 0x34).count(), 1);
        assert!(!m.requests.iter().any(|r| r[3] == 0x22));
    }
}

#[test]
fn only_successful_key_verification_identifies_the_partner() {
    for status in [6, 17, 0x34] {
        let mut m = Module {
            policy: 3,
            verify_status: Some(status),
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        s.permit(90).unwrap();
        assert!(matches!(s.next_update(), Some(Update::JoinStatus(_))));
        assert_eq!(
            matches!(s.next_update(), Some(Update::Verified(0x0102030405060709))),
            status == 0x34
        );
    }
}

#[test]
fn search_restores_request_policy_after_child_join() {
    for (matches, original) in [(false, 0x50), (true, 0x50), (true, 0x51), (true, 0x52)] {
        let mut m = Module {
            policy: 3,
            transient_timeout: 300,
            request_policy: original,
            child: matches,
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        s.permit(90).unwrap();
        s.poll().unwrap();
        s.permit(0).unwrap();
        drop(s);
        assert_eq!(m.request_policy, original);
        assert_eq!(
            m.requests.iter().filter(|v| v[3] == 0xaf).count(),
            usize::from(matches)
        );
        let changes: Vec<u8> = m
            .requests
            .iter()
            .filter(|v| v[3] == 0x55)
            .map(|v| v[6])
            .collect();
        if matches && original == 0x50 {
            assert_eq!(changes, [0x52, 0x50]);
        } else {
            assert!(changes.is_empty());
        }
    }
}

#[test]
fn temporary_key_requires_a_bounded_timeout() {
    for transient_timeout in [0, 300, 301] {
        let mut m = Module {
            policy: 3,
            child: true,
            transient_timeout,
            request_policy: 0x50,
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        s.permit(90).unwrap();
        s.poll().unwrap();
        s.close_joining().unwrap();
        drop(s);
        assert_eq!(
            m.requests.iter().any(|r| r[3] == 0xaf),
            transient_timeout == 300
        );
        assert_eq!(m.request_policy, 0x50);
    }
}

#[test]
fn existing_network_only_and_manual_permit() {
    let mut m = Module::default();
    let mut session = Session::resume_or_form(&mut m).unwrap();
    assert_eq!(session.ieee, 0x0102030405060708);
    assert_eq!(session.channel, 19);
    session.permit(255).unwrap();
    session.permit(0).unwrap();
    assert!(matches!(session.next_update(), Some(Update::JoinStatus(_))));
    assert!(matches!(session.next_update(), Some(Update::Closed)));
    assert!(matches!(session.next_update(), Some(Update::JoinStatus(_))));
    drop(session);
    let ids: Vec<_> = m.requests.iter().map(|d| d[3]).collect();
    assert_eq!(
        ids,
        [
            8, 19, 24, 82, 40, 83, 82, 40, 82, 2, 23, 24, 40, 38, 86, 85, 86, 34, 34, 85, 86
        ]
    );
    assert_eq!(m.requests[17][5], 90);
    assert_eq!(m.requests[18][5], 0);
    assert_eq!(m.policy, 0);
}

#[test]
fn rejected_permit_is_not_reported_as_success() {
    let mut m = Module {
        permit_status: 0x70,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    assert!(s.permit(180).unwrap_err().contains("0x70"));
    assert!(!s.failed());
    drop(s);
    assert_eq!(m.policy, 0);
}

#[test]
fn policy_restored_even_if_closed_callback_is_missing() {
    let mut m = Module {
        policy: 8,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    s.permit(1).unwrap();
    assert!(s.permit(180).is_err());
    std::thread::sleep(std::time::Duration::from_millis(1010));
    s.poll().unwrap();
    drop(s);
    assert_eq!(m.policy, 8);
    let changes: Vec<u8> = m
        .requests
        .iter()
        .filter(|v| v[3] == 0x55)
        .map(|v| v[6])
        .collect();
    assert_eq!(changes, [9, 8]);
}

#[test]
fn already_permitted_policy_is_never_written() {
    let mut m = Module {
        policy: 1,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    s.permit(180).unwrap();
    s.permit(0).unwrap();
    drop(s);
    assert!(m.requests.iter().all(|v| v[3] != 0x55));
}

#[test]
fn restricted_policies_are_preserved() {
    for policy in [4, 16, 32, 255] {
        let mut m = Module {
            policy,
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        assert!(s.permit(60).is_err());
        drop(s);
        assert!(m.requests.iter().all(|r| !matches!(r[3], 0x55 | 0x22)));
    }
}

#[test]
fn only_accepted_join_is_reported() {
    for decision in [0, 1, 2, 4, 0xff] {
        let mut m = Module {
            join_decision: Some(decision),
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        s.permit(180).unwrap();
        assert!(matches!(s.next_update(), Some(Update::JoinStatus(_))));
        if decision <= 1 {
            assert!(matches!(
                s.next_update(),
                Some(Update::Announce {
                    nwk: 0x1234,
                    ieee: 0x0102030405060708,
                    paired: true
                })
            ));
        } else {
            assert!(matches!(s.next_update(), Some(Update::JoinStatus(_))));
        }
        assert!(s.next_update().is_none());
    }
}

#[test]
fn failed_resume_never_forms_or_opens_network() {
    for mut m in [
        Module {
            no_network: true,
            ..Default::default()
        },
        Module {
            insecure: true,
            ..Default::default()
        },
        Module {
            profile: 1,
            ..Default::default()
        },
        Module {
            init_error: 0x93,
            ..Default::default()
        },
    ] {
        assert!(Session::resume_or_form(&mut m).is_err());
        assert_eq!(m.resets, 1);
        assert!(
            m.requests
                .iter()
                .all(|d| !matches!(d[3], 0x1e | 0x20 | 0x22 | 0x68))
        );
    }
}

#[test]
fn report_and_delivery_can_precede_unicast_response() {
    let mut m = Module {
        profile: 2,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    assert_eq!(s.identify(0x1234).unwrap(), 0x0102030405060708);
    assert_eq!(&s.describe(0x1234, None).unwrap()[4..], &[1, 1]);
    s.send(0x1234, 1, 0x104, 6, &[0x11, 2, 1]).unwrap();
    let Some(Update::Message(report)) = s.next_update() else {
        panic!()
    };
    assert_eq!(
        (report.src, report.src_ep, report.cluster, report.lqi),
        (0x1234, 1, 6, 200)
    );
    assert_eq!(report.data, [0x18, 3, 10, 0, 0, 16, 1]);
    drop(s);
    assert!(m.requests.iter().all(|r| r[3] != 0x53));
}

#[test]
fn post_join_suffix_is_not_part_of_zdo_or_zcl_payload() {
    let mut m = Module {
        incoming_suffix: &[0xa5],
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    s.send(0x1234, 1, 0x104, 6, &[0x11, 2, 1]).unwrap();
    let Some(Update::Message(report)) = s.next_update() else {
        panic!("отчёт ZCL потерян после сопряжения")
    };
    assert_eq!(report.data, [0x18, 3, 10, 0, 0, 16, 1]);
    assert_eq!(&s.describe(0x1234, None).unwrap()[4..], &[1, 1]);
}

#[test]
fn unexpected_long_suffix_is_not_forwarded() {
    let mut m = Module {
        incoming_suffix: &[0xa5, 0x00],
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    s.send(0x1234, 1, 0x104, 6, &[0x11, 2, 1]).unwrap();
    assert!(s.next_update().is_none());
}

#[test]
fn failed_delivery_and_broadcast_are_not_success() {
    let mut m = Module {
        delivery: 0x66,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    assert!(s.identify(0).is_err());
    assert!(s.identify(0xffff).is_err());
    assert!(s.send(0xffff, 1, 0x104, 6, &[0x11, 2, 1]).is_err());
    assert!(
        s.send(0x1234, 1, 0x104, 6, &[0x11, 2, 1])
            .unwrap_err()
            .contains("0x66")
    );
    assert!(!s.failed());
}

#[test]
fn network_down_stops_session() {
    let mut m = Module {
        down: true,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    for _ in 0..5 {
        if s.poll().is_err() {
            break;
        }
    }
    assert!(s.failed());
    assert!(s.permit(180).is_err());
    drop(s);
    assert_eq!(m.resets, 1);
    assert_eq!(m.requests.last().unwrap()[3], 0x26);
}

fn blank_module() -> Module {
    Module {
        blank: true,
        init_error: 0x93,
        ..Default::default()
    }
}

#[test]
fn forms_once_only_after_consistent_empty_state() {
    for profile in [0, 2] {
        let mut m = Module {
            profile,
            ..blank_module()
        };
        let session = Session::resume_or_form(&mut m).unwrap();
        assert_eq!(session.channel, 15);
        assert!(session.created_network);
        drop(session);
        let ids: Vec<_> = m.requests.iter().map(|r| r[3]).collect();
        let init = ids.iter().position(|&id| id == 0x17).unwrap();
        assert_eq!(
            &ids[init..],
            &[
                0x17, 0x28, 0x26, 0x56, 0x27, 0x28, 0x28, 0x18, 0x28, 0x27, 0x68, 0x1e, 0x18, 0x28,
                0x27
            ]
        );
        assert_eq!(m.resets, 1);
    }
}

#[test]
fn formation_disables_unsecured_rejoins_only_on_a_confirmed_blank_module() {
    let mut m = Module {
        policy: 3,
        ..blank_module()
    };
    assert_eq!(Session::resume_or_form(&mut m).unwrap().channel, 15);
    assert_eq!(m.policy, 1);
    let ids: Vec<_> = m.requests.iter().map(|r| r[3]).collect();
    assert!(ids.windows(4).any(|w| w == [0x55, 0x56, 0x68, 0x1e]));

    let mut m = Module {
        policy: 3,
        ignore_policy_change: true,
        ..blank_module()
    };
    assert!(Session::resume_or_form(&mut m).is_err());
    assert!(!m.requests.iter().any(|r| matches!(r[3], 0x68 | 0x1e)));

    let mut m = Module {
        policy: 3,
        stale_pan: true,
        ..blank_module()
    };
    assert!(Session::resume_or_form(&mut m).is_err());
    assert!(
        !m.requests
            .iter()
            .any(|r| matches!(r[3], 0x55 | 0x68 | 0x1e))
    );
}

fn after_leave() -> Module {
    Module {
        profile: 2,
        previous_channel: Some(24),
        unjoined_id: Some(0xfffe),
        policy: 3,
        ..blank_module()
    }
}

#[test]
fn forms_after_confirmed_leave_only_once() {
    for profile in [0, 2] {
        for channel in [11, 15, 24, 26] {
            let mut m = Module {
                profile,
                previous_channel: Some(channel),
                ..after_leave()
            };
            assert_eq!(Session::resume_or_form(&mut m).unwrap().channel, 15);
            assert_eq!(m.policy, 1);
            for command in [0x17, 0x68, 0x1e] {
                assert_eq!(m.requests.iter().filter(|r| r[3] == command).count(), 1);
            }
            assert!(m.requests.iter().all(|r| !matches!(r[3], 0x20 | 0x22)));
        }
    }
}

#[test]
fn inconsistent_leave_state_never_changes_policy_or_network() {
    let invalid = [
        Module {
            unjoined_id: None,
            ..after_leave()
        },
        Module {
            unjoined_id: Some(0),
            ..after_leave()
        },
        Module {
            previous_channel: None,
            ..after_leave()
        },
        Module {
            previous_channel: Some(27),
            ..after_leave()
        },
        Module {
            init_error: 0,
            ..after_leave()
        },
        Module {
            profile: 0,
            change_at_read: Some(1),
            ..after_leave()
        },
        Module {
            unexpected_event: true,
            ..after_leave()
        },
    ];
    let changed = (1..=6).map(|i| Module {
        change_at_read: Some(i),
        ..after_leave()
    });
    for mut m in invalid.into_iter().chain(changed) {
        assert!(Session::resume_or_form(&mut m).is_err());
        assert!(
            m.requests
                .iter()
                .all(|r| !matches!(r[3], 0x55 | 0x68 | 0x1e | 0x20 | 0x22))
        );
    }
}

#[test]
fn ambiguous_network_never_writes_security_or_forms() {
    for mut m in [
        Module {
            stale_role: true,
            ..blank_module()
        },
        Module {
            stale_pan: true,
            ..blank_module()
        },
        Module {
            has_node_id: true,
            ..blank_module()
        },
        Module {
            busy: true,
            ..blank_module()
        },
        Module {
            unexpected_event: true,
            ..blank_module()
        },
        Module {
            unexpected_up: true,
            ..blank_module()
        },
        Module {
            init_error: 0,
            ..blank_module()
        },
        Module {
            init_error: 0x70,
            ..blank_module()
        },
        Module {
            policy: 4,
            ..blank_module()
        },
        Module {
            insecure: true,
            ..blank_module()
        },
    ] {
        assert!(Session::resume_or_form(&mut m).is_err());
        assert!(
            m.requests
                .iter()
                .all(|r| !matches!(r[3], 0x68 | 0x1e | 0x20 | 0x22))
        );
    }
    let mut m = blank_module();
    assert!(Session::resume(&mut m).is_err());
    assert!(!m.requests.iter().any(|r| matches!(r[3], 0x68 | 0x1e)));
}

#[test]
fn formation_errors_never_retry_or_open_joining() {
    for mut m in [
        Module {
            security_error: 1,
            ..blank_module()
        },
        Module {
            form_error: 1,
            ..blank_module()
        },
        Module {
            wrong_pan: true,
            ..blank_module()
        },
    ] {
        assert!(Session::resume_or_form(&mut m).is_err());
        assert_eq!(m.requests.iter().filter(|r| r[3] == 0x68).count(), 1);
        assert_eq!(
            m.requests.iter().filter(|r| r[3] == 0x1e).count(),
            usize::from(m.security_error == 0)
        );
        assert!(m.requests.iter().all(|r| !matches!(r[3], 0x20 | 0x22)));
        assert_eq!(m.resets, 1);
    }
}

#[test]
fn second_start_restores_generated_network_without_overwriting_it() {
    let mut first = blank_module();
    Session::resume_or_form(&mut first).unwrap();
    let mut reboot = Module {
        profile: 2,
        blank: true,
        formed: first.formed.take(),
        ..Default::default()
    };
    let restored = Session::resume_or_form(&mut reboot).unwrap();
    assert_eq!(restored.channel, 15);
    assert!(!restored.created_network);
    drop(restored);
    assert!(
        !reboot
            .requests
            .iter()
            .any(|r| matches!(r[3], 0x68 | 0x1e | 0x22))
    );
}

#[test]
fn shutdown_closes_joining_and_restores_both_policies_once() {
    let mut m = Module {
        child: true,
        transient_timeout: 300,
        request_policy: 0x50,
        ..Default::default()
    };
    let mut s = Session::resume_or_form(&mut m).unwrap();
    s.close_joining().unwrap();
    s.permit(90).unwrap();
    s.poll().unwrap();
    s.close_joining().unwrap();
    s.close_joining().unwrap();
    drop(s);
    assert_eq!((m.policy, m.request_policy), (0, 0x50));
    let permit: Vec<_> = m
        .requests
        .iter()
        .filter(|r| r[3] == 0x22)
        .map(|r| r[5])
        .collect();
    assert_eq!(permit, [90, 0]);
    let changes: Vec<_> = m
        .requests
        .iter()
        .filter(|r| r[3] == 0x55)
        .map(|r| (r[5], r[6]))
        .collect();
    assert_eq!(changes, [(0, 1), (5, 0x52), (5, 0x50), (0, 0)]);
}

#[test]
fn failed_request_policy_restore_does_not_skip_trust_center() {
    let mut m = Module {
        child: true,
        transient_timeout: 300,
        request_policy: 0x50,
        reject_first_restore: true,
        ..Default::default()
    };
    let mut s = Session::resume_or_form(&mut m).unwrap();
    s.permit(90).unwrap();
    s.poll().unwrap();
    assert!(s.permit(0).unwrap_err().contains("TC_KEY_REQUEST"));
    assert!(s.permit(180).is_err());
    s.close_joining().unwrap();
    drop(s);
    let changes: Vec<_> = m
        .requests
        .iter()
        .filter(|r| r[3] == 0x55)
        .map(|r| (r[5], r[6]))
        .collect();
    assert_eq!(changes, [(0, 1), (5, 0x52), (5, 0x50), (0, 0), (5, 0x50)]);
    assert_eq!((m.policy, m.request_policy), (0, 0x50));
}

#[test]
fn rejected_close_keeps_original_window_until_confirmed() {
    let mut m = Module {
        reject_first_close: true,
        ..Default::default()
    };
    let mut s = Session::resume_or_form(&mut m).unwrap();
    s.permit(90).unwrap();
    assert!(s.permit(0).is_err());
    assert!(s.permit(180).is_err());
    s.close_joining().unwrap();
    drop(s);
    assert_eq!(m.policy, 0);
    let permit: Vec<_> = m
        .requests
        .iter()
        .filter(|r| r[3] == 0x22)
        .map(|r| r[5])
        .collect();
    assert_eq!(permit, [90, 0, 0]);
}

#[test]
fn endpoint_is_registered_before_network_init() {
    for status in [0, 0x36, 0x35] {
        let mut m = Module {
            endpoint_status: status,
            ..Default::default()
        };
        let ok = Session::resume(&mut m).is_ok();
        assert_eq!(ok, status != 0x35);
        assert_eq!(m.requests.iter().filter(|r| r[3] == 2).count(), 1);
        assert_eq!(m.requests.iter().any(|r| r[3] == 0x17), ok);
    }
}

#[test]
fn manual_search_prepares_only_the_first_child_then_restores_policy() {
    for child in [false, true] {
        let mut m = Module {
            policy: 3,
            child,
            another_child: child,
            transient_timeout: 300,
            request_policy: 0x50,
            ..Default::default()
        };
        let mut s = Session::resume(&mut m).unwrap();
        s.permit(90).unwrap();
        s.poll().unwrap();
        s.close_joining().unwrap();
        drop(s);
        let commands: Vec<_> = m
            .requests
            .iter()
            .filter(|r| matches!(r[3], 0x22 | 0xaf | 0x55))
            .map(|r| r[3])
            .collect();
        if child {
            assert_eq!(commands, [0x22, 0xaf, 0x55, 0x22, 0x55]);
        } else {
            assert_eq!(commands, [0x22, 0x22]);
        }
        assert_eq!((m.policy, m.request_policy), (3, 0x50));
    }
}

#[test]
fn manual_search_closes_if_child_preparation_fails() {
    let mut m = Module {
        child: true,
        request_policy: 0x50,
        transient_timeout: 0,
        ..Default::default()
    };
    let mut s = Session::resume(&mut m).unwrap();
    s.permit(90).unwrap();
    s.poll().unwrap();
    drop(s);
    assert_eq!((m.policy, m.request_policy), (0, 0x50));
    assert!(!m.requests.iter().any(|r| r[3] == 0xaf));
    assert_eq!(
        m.requests
            .iter()
            .filter(|r| r[3] == 0x22)
            .map(|r| r[5])
            .collect::<Vec<_>>(),
        [90, 0]
    );
}

#[test]
fn confirmed_leave_does_not_require_aps_ack() {
    for leave_case in [1, 2] {
        for omit_delivery in [true, false] {
            let mut m = Module {
                leave_case,
                omit_delivery,
                delivery: 0x66,
                ..Default::default()
            };
            let mut s = Session::resume(&mut m).unwrap();
            s.leave(0x1234, 0x0102030405060709).unwrap();
            drop(s);
            assert_eq!(m.requests.iter().filter(|r| r[3] == 0x34).count(), 1);
        }
    }
}
