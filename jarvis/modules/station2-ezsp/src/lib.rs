//! ASH/EZSP v8 для Станции 2. `Driver` выполняет диагностику,
//! `session::Session` запускает и обслуживает сеть Zigbee.
//! UART открывает только вызывающая сторона.
#![forbid(unsafe_code)]

pub mod session;

use std::time::{Duration, Instant};
use zigbee_ash::{Connection, Decoder, Event as AshEvent};
use zigbee_ezsp::{
    Callback, ProtocolVersion, Response,
    frame::{self, Format},
    ids::{frame as id, network_status},
};

const V8: ProtocolVersion = ProtocolVersion(8);
const GET_XNCP_INFO: u16 = 0x0013;
const TIMEOUT: Duration = Duration::from_secs(5);

/// Диагностика не публикует PAN, IEEE-адреса и содержимое сообщений устройств.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Version {
        protocol: u8,
        stack: u16,
    },
    Xncp {
        manufacturer: u16,
        version: u16,
    },
    NetworkState(u8),
    Network {
        node_type: u8,
        channel: u8,
    },
    StackStatus(u8),
    Incoming {
        profile: u16,
        cluster: u16,
        lqi: u8,
        rssi: i8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Link,
    Timeout,
    Malformed,
    UnexpectedResponse,
    IncompatibleVersion { protocol: u8, stack_type: u8 },
    Rejected { command: u16, status: u8 },
    Stopped,
}

// Диагностический обмен ограничен командами чтения.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Query {
    Version,
    Xncp,
    State,
    Parameters,
}

impl Query {
    fn id(self) -> u16 {
        match self {
            Self::Version => id::VERSION,
            Self::Xncp => GET_XNCP_INFO,
            Self::State => id::NETWORK_STATE,
            Self::Parameters => id::GET_NETWORK_PARAMETERS,
        }
    }

    fn format(self) -> Format {
        if self == Self::Version {
            Format::Legacy
        } else {
            Format::Extended
        }
    }
}

pub struct Driver {
    link: Connection,
    decoder: Decoder,
    pending: Option<(Query, Instant)>,
    sequence: u8,
    stopped: bool,
}

impl Driver {
    /// Принимает установленный ASH-канал до первой команды EZSP.
    /// Начальное рукопожатие выполняет вызывающая сторона.
    pub fn start(mut link: Connection, now: Instant) -> Result<Self, Error> {
        if !link.is_connected()
            || !matches!(link.poll_event(), Some(AshEvent::Connected { .. }))
            || link.counters().tx_data != 0
            || link.counters().rx_data != 0
            || link.poll_transmit().is_some()
        {
            return Err(Error::Link);
        }
        let mut driver = Self {
            link,
            decoder: Decoder::new(),
            pending: None,
            sequence: 0,
            stopped: false,
        };
        driver.request(Query::Version, now)?;
        Ok(driver)
    }

    pub fn ready(&self) -> bool {
        !self.stopped && self.pending.is_none()
    }

    /// Забрать очередной кадр ASH, включая подтверждения и повторы.
    pub fn transmit(&mut self) -> Option<Vec<u8>> {
        if self.stopped {
            return None;
        }
        self.link.poll_transmit()
    }

    /// Подавать произвольные фрагменты потока. Пустой срез обслуживает таймеры.
    pub fn advance(&mut self, bytes: &[u8], now: Instant) -> Result<Vec<Event>, Error> {
        if self.stopped {
            return Err(Error::Stopped);
        }
        let result = self.process(bytes, now);
        self.stopped = result.is_err();
        result
    }

    fn process(&mut self, bytes: &[u8], now: Instant) -> Result<Vec<Event>, Error> {
        if self.pending.is_some_and(|(_, deadline)| now >= deadline) {
            return Err(Error::Timeout);
        }
        let mut events = Vec::new();
        for &byte in bytes {
            match self.decoder.push(byte) {
                Some(Ok(frame)) => self.link.handle_frame(frame, now),
                Some(Err(error)) => self.link.handle_bad_frame(error, now),
                None => continue,
            }
            self.drain(now, &mut events)?;
        }
        self.link.handle_timeout(now);
        self.drain(now, &mut events)?;
        Ok(events)
    }

    fn drain(&mut self, now: Instant, events: &mut Vec<Event>) -> Result<(), Error> {
        while let Some(event) = self.link.poll_event() {
            let AshEvent::Data(data) = event else {
                return Err(Error::Link);
            };
            let format = self.pending.map_or(Format::Extended, |(q, _)| q.format());
            let header = frame::parse(&data, format).map_err(|_| Error::Malformed)?;
            // Сеанс относится только к сети с индексом 0.
            if !header.is_response()
                || header.truncated()
                || header.overflow()
                || header.control & 0x60 != 0
            {
                return Err(Error::Malformed);
            }
            if header.is_callback() {
                if format == Format::Legacy {
                    return Err(Error::UnexpectedResponse);
                }
                if let Some(event) = callback(header.frame_id, header.params)? {
                    events.push(event);
                }
                continue;
            }
            let (query, _) = self.pending.take().ok_or(Error::UnexpectedResponse)?;
            if header.seq != self.sequence {
                return Err(Error::UnexpectedResponse);
            }
            if header.frame_id == id::INVALID_COMMAND {
                let [status] = header.params else {
                    return Err(Error::Malformed);
                };
                return Err(Error::Rejected {
                    command: query.id(),
                    status: *status,
                });
            }
            if header.frame_id != query.id() {
                return Err(Error::UnexpectedResponse);
            }
            let (event, next) = response(query, header.params)?;
            events.push(event);
            if let Some(next) = next {
                self.sequence = self.sequence.wrapping_add(1);
                self.request(next, now)?;
            }
        }
        Ok(())
    }

    fn request(&mut self, query: Query, now: Instant) -> Result<(), Error> {
        let args: &[u8] = if query == Query::Version {
            &[V8.0]
        } else {
            &[]
        };
        let data = frame::encode(query.format(), self.sequence, 0, query.id(), args);
        self.link.send(data, now).map_err(|_| Error::Link)?;
        self.pending = Some((query, now + TIMEOUT));
        Ok(())
    }
}

fn response(query: Query, data: &[u8]) -> Result<(Event, Option<Query>), Error> {
    if matches!(query, Query::Xncp | Query::Parameters) {
        let &status = data.first().ok_or(Error::Malformed)?;
        if status != 0 {
            return Err(Error::Rejected {
                command: query.id(),
                status,
            });
        }
    }
    if query == Query::Xncp {
        // getXncpInfo отсутствует в типизированных командах zigbee-ezsp 0.5.
        let [0, a, b, c, d] = data else {
            return Err(Error::Malformed);
        };
        let manufacturer = u16::from_le_bytes([*a, *b]);
        let version = u16::from_le_bytes([*c, *d]);
        return Ok((
            Event::Xncp {
                manufacturer,
                version,
            },
            Some(Query::State),
        ));
    }
    match Response::decode(V8, query.id(), data).map_err(|_| Error::Malformed)? {
        Response::Version {
            protocol_version: protocol,
            stack_type,
            stack_version: stack,
        } if data.len() == 4 => {
            if protocol != V8.0 || stack_type != 2 {
                return Err(Error::IncompatibleVersion {
                    protocol,
                    stack_type,
                });
            }
            Ok((Event::Version { protocol, stack }, Some(Query::Xncp)))
        }
        Response::NetworkState { state }
            if data.len() == 1 && state <= network_status::LEAVING_NETWORK =>
        {
            let next = (state == network_status::JOINED_NETWORK).then_some(Query::Parameters);
            Ok((Event::NetworkState(state), next))
        }
        Response::GetNetworkParameters {
            node_type,
            parameters,
            ..
        } if data.len() == 22 => {
            let channel = parameters.radio_channel;
            if !(11..=26).contains(&channel) {
                return Err(Error::Malformed);
            }
            Ok((Event::Network { node_type, channel }, None))
        }
        _ => Err(Error::Malformed),
    }
}

// В EZSP v8 заголовок incomingMessageHandler занимает 19 байт с полем длины.
// После сопряжения NCP Станции 2 может добавить один байт за пределами
// сообщения. В ZDO и ZCL передаём только объявленную длину, проверенную декодером.
fn valid_incoming_len(params: &[u8], payload: &[u8]) -> bool {
    matches!(params.len().checked_sub(payload.len()), Some(19 | 20))
}

fn callback(frame_id: u16, data: &[u8]) -> Result<Option<Event>, Error> {
    if !matches!(
        frame_id,
        id::STACK_STATUS_HANDLER | id::INCOMING_MESSAGE_HANDLER
    ) {
        return Ok(None);
    }
    let event = match Callback::decode(V8, frame_id, data).map_err(|_| Error::Malformed)? {
        Callback::StackStatus { status } if data.len() == 1 => Event::StackStatus(status.raw as u8),
        Callback::IncomingMessage {
            aps, info, payload, ..
        } if valid_incoming_len(data, &payload) => Event::Incoming {
            profile: aps.profile_id,
            cluster: aps.cluster_id,
            lqi: info.last_hop_lqi,
            rssi: info.last_hop_rssi,
        },
        _ => return Err(Error::Malformed),
    };
    Ok(Some(event))
}
