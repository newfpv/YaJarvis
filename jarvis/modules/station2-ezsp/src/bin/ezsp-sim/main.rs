//! Два конца ASH в памяти. Здесь нет выбора порта или доступа к оборудованию.
use jarvis_station2_ezsp::{Driver, Event};
use std::time::Instant;
use zigbee_ash::{Connection, Decoder, Event as AshEvent, Role};

#[cfg(test)]
mod tests;

struct Emulator {
    link: Connection,
    decoder: Decoder,
}

impl Emulator {
    fn pair(now: Instant) -> (Connection, Self) {
        let mut host = Connection::new(Role::Host, Default::default());
        let mut ncp = Self {
            link: Connection::new(Role::Ncp, Default::default()),
            decoder: Decoder::new(),
        };
        // Только виртуальная пара. Начальный RST целиком потребляется эмулятором.
        host.reset(now);
        ncp.receive(&host.poll_transmit().unwrap(), now);
        assert!(matches!(
            ncp.link.poll_event(),
            Some(AshEvent::Connected { .. })
        ));
        let mut decoder = Decoder::new();
        for byte in ncp.link.poll_transmit().unwrap() {
            if let Some(frame) = decoder.push(byte) {
                host.handle_frame(frame.unwrap(), now);
            }
        }
        (host, ncp)
    }

    fn receive(&mut self, bytes: &[u8], now: Instant) {
        for &byte in bytes {
            if let Some(frame) = self.decoder.push(byte) {
                self.link.handle_frame(frame.unwrap(), now);
            }
        }
    }

    fn commands(&mut self, driver: &mut Driver, now: Instant) -> Vec<Vec<u8>> {
        while let Some(bytes) = driver.transmit() {
            self.receive(&bytes, now);
        }
        let mut commands = Vec::new();
        while let Some(event) = self.link.poll_event() {
            let AshEvent::Data(data) = event else {
                panic!("Лишнее событие ASH")
            };
            commands.push(data);
        }
        commands
    }

    fn deliver(&mut self, driver: &mut Driver, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(bytes) = self.link.poll_transmit() {
            // Границы чтения произвольны, в том числе внутри escape-последовательности.
            for chunk in bytes.chunks(3) {
                events.extend(driver.advance(chunk, now).unwrap());
            }
        }
        events
    }
}

// Независимые от кодека EZSP эталонные кадры. Последние два ответа синтетические.
const SESSION: &[(&[u8], &[u8])] = &[
    (&[0, 0, 0, 8], &[0, 0x80, 0, 8, 2, 0, 0x6A]),
    (
        &[1, 0, 1, 0x13, 0],
        &[1, 0x80, 1, 0x13, 0, 0, 0x41, 0x59, 1, 0],
    ),
    (&[2, 0, 1, 0x18, 0], &[2, 0x80, 1, 0x18, 0, 2]),
    (
        &[3, 0, 1, 0x28, 0],
        &[
            3, 0x80, 1, 0x28, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 15, 0, 0, 0, 0, 0, 0x80, 0,
            0,
        ],
    ),
];

fn simulate() -> Vec<Event> {
    let now = Instant::now();
    let (link, mut ncp) = Emulator::pair(now);
    let mut driver = Driver::start(link, now).unwrap();
    let mut events = Vec::new();
    for &(request, response) in SESSION {
        assert_eq!(ncp.commands(&mut driver, now), [request]);
        ncp.link.send(response.to_vec(), now).unwrap();
        events.extend(ncp.deliver(&mut driver, now));
    }
    assert!(driver.ready());
    assert!(ncp.commands(&mut driver, now).is_empty());
    assert!(ncp.link.poll_timeout().is_none());
    events
}

fn main() {
    println!("Эмулятор Станции 2. Сеть и канал вымышленные, подключение к колонке отсутствует.");
    for event in simulate() {
        match event {
            Event::Version { protocol, stack } => println!(
                "EZSP v{protocol}, EmberZNet {}.{}.{}.{}",
                stack >> 12,
                stack >> 8 & 15,
                stack >> 4 & 15,
                stack & 15
            ),
            Event::Xncp {
                manufacturer,
                version,
            } => println!("XNCP 0x{manufacturer:04X}, версия {version}"),
            Event::NetworkState(2) => println!("Узел в сети"),
            Event::Network {
                node_type: 1,
                channel,
            } => println!("Координатор, канал {channel}"),
            _ => {}
        }
    }
}
