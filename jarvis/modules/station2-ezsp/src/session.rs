//! Один владелец порта, один запрос EZSP за раз. Входящие события во время
//! ожидания ответа сохраняются. После обрыва сеанс больше не используется.
use super::{Driver, Event, TIMEOUT, V8};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::time::{Duration, Instant};
use zigbee_ash::{Config, Connection, Decoder, Event as AshEvent, Role};
use zigbee_ezsp::{
    ApsFrame, Callback, Command,
    frame::{self, Format},
    ids::{aps_option, config, decision, frame as id, policy, tc_decision},
};

mod formation;

const HA_ENDPOINT: u8 = 1;
const HA_PROFILE: u16 = 0x0104;
const COMBINED_INTERFACE: u16 = 0x0005;
const EZSP_ERROR_INVALID_VALUE: u8 = 0x36;

type Result<T> = std::result::Result<T, String>;

pub struct Message {
    pub src: u16,
    pub src_ep: u8,
    pub dst_ep: u8,
    pub profile: u16,
    pub cluster: u16,
    pub data: Vec<u8>,
    pub lqi: u8,
}

pub enum Update {
    Message(Message),
    Announce { nwk: u16, ieee: u64, paired: bool },
    Left(u64),
    Verified(u64),
    JoinStatus(String),
    Closed,
}

pub struct Session<P> {
    port: P,
    link: Connection,
    decoder: Decoder,
    seq: u8,
    up: bool,
    network_activity: bool,
    failed: bool,
    updates: VecDeque<Update>,
    delivery: Option<(u8, u16, u8)>,
    child_left: Option<(u16, u64)>,
    restore_policy: Option<u8>,
    restore_request: Option<u8>,
    awaiting_child: bool,
    joining_child: Option<u64>,
    permit_end: Option<Instant>,
    pub channel: u8,
    /// Сеть создана в этом сеансе, а не восстановлена из памяти NCP.
    pub created_network: bool,
    pub ieee: u64,
}

fn io_err(e: std::io::Error) -> String {
    format!("UART Zigbee: {e}")
}
fn check(status: u8, what: &str) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{what}: статус 0x{status:02X}"))
    }
}

impl<P: Read + Write> Session<P> {
    /// Восстанавливает только ранее созданную сеть.
    pub fn resume(port: P) -> Result<Self> {
        Self::start(port, false)
    }

    /// Разрешает создание сети, если NCP подтвердил отсутствие сохранённой сети.
    pub fn resume_or_form(port: P) -> Result<Self> {
        Self::start(port, true)
    }

    /// Порт должен возвращать Ok(0) после короткого таймаута чтения.
    fn start(mut port: P, allow_form: bool) -> Result<Self> {
        let mut link = Connection::new(
            Role::Host,
            Config {
                tx_window: 1,
                rst_attempts: 1,
                ..Config::default()
            },
        );
        let mut decoder = Decoder::new();
        let mut buf = [0; 256];
        let start = Instant::now();
        link.reset(start);
        let reset = link.poll_transmit().ok_or("ASH: нет RST")?;
        port.write_all(&reset).map_err(io_err)?;
        while !link.is_connected() {
            if start.elapsed() >= TIMEOUT {
                return Err("Нет ответа ASH RSTACK".into());
            }
            let n = port.read(&mut buf).map_err(io_err)?;
            for byte in &buf[..n] {
                if let Some(Ok(
                    f @ zigbee_ash::Frame::RstAck {
                        version: 2,
                        code: 11,
                    },
                )) = decoder.push(*byte)
                {
                    link.handle_frame(f, Instant::now());
                    break;
                }
            }
        }
        let mut probe = Driver::start(link, Instant::now()).map_err(|e| format!("ASH: {e:?}"))?;
        let mut events = vec![];
        loop {
            while let Some(bytes) = probe.transmit() {
                port.write_all(&bytes).map_err(io_err)?;
            }
            if probe.ready() {
                break;
            }
            let n = port.read(&mut buf).map_err(io_err)?;
            events.extend(
                probe
                    .advance(&buf[..n], Instant::now())
                    .map_err(|e| format!("Проверка EZSP: {e:?}"))?,
            );
        }
        if !matches!(
            events.as_slice(),
            [
                Event::Version {
                    protocol: 8,
                    stack: 0x6a00
                },
                Event::Xncp {
                    manufacturer: 0x5941,
                    version: 1
                },
                Event::NetworkState(0)
            ]
        ) {
            return Err("Неожиданная прошивка или состояние Zigbee. Запуск остановлен".into());
        }
        let mut s = Self {
            port,
            link: probe.link,
            decoder: probe.decoder,
            seq: probe.sequence,
            up: false,
            network_activity: false,
            failed: false,
            updates: VecDeque::new(),
            delivery: None,
            child_left: None,
            restore_policy: None,
            restore_request: None,
            awaiting_child: false,
            joining_child: None,
            permit_end: None,
            channel: 0,
            created_network: false,
            ieee: 0,
        };
        let mut before_profile = None;
        match s.config(config::STACK_PROFILE)? {
            0 => {
                let before = s.call(Command::GetNetworkParameters)?;
                if before.len() != 22 || before[0] != 0x93 {
                    return Err("Неожиданные параметры до установки профиля".into());
                }
                before_profile = Some(before);
                s.status(
                    Command::SetConfigurationValue {
                        config_id: config::STACK_PROFILE,
                        value: 2,
                    },
                    "Профиль Zigbee",
                )?;
                if s.config(config::STACK_PROFILE)? != 2 {
                    return Err("Не удалось установить профиль Zigbee PRO".into());
                }
            }
            2 => {}
            _ => return Err("Неизвестный профиль Zigbee".into()),
        }
        let params = s.call(Command::GetNetworkParameters)?;
        if s.config(config::SECURITY_LEVEL)? != 5 {
            return Err("Неожиданный уровень безопасности Zigbee".into());
        }
        // Таблица конечных точек NCP очищается при сбросе. После NETWORK_UP
        // стек уже не принимает addEndpoint.
        s.add_endpoint()?;
        if allow_form && let Some(node_id) = formation::unjoined_node_id(&params) {
            if before_profile.is_some_and(|before| before != params) {
                return Err("Параметры сети изменились при настройке профиля Zigbee".into());
            }
            s.form_if_empty(&params, node_id)?;
            s.created_network = true;
        } else {
            let channel = Self::coordinator_channel(&params)?;
            s.status(
                Command::NetworkInit { bitmask: 0 },
                "Восстановление сети Zigbee",
            )?;
            let active = s.wait_for_network()?;
            if Self::coordinator_channel(&active)? != channel {
                return Err("Изменился канал восстановленной сети".into());
            }
            s.channel = channel;
            s.ieee = s.read_ieee()?;
        }
        Ok(s)
    }

    fn add_endpoint(&mut self) -> Result<()> {
        let reply = self.call(Command::AddEndpoint {
            endpoint: HA_ENDPOINT,
            profile_id: HA_PROFILE,
            device_id: COMBINED_INTERFACE,
            device_version: 0,
            // Команды кнопок и уведомления IAS. Клиентские кластеры
            // соответствуют устройствам, которые опрашивает координатор.
            input_clusters: vec![0x0000, 0x0003, 0x0005, 0x0006, 0x0008, 0x0300, 0x0500],
            output_clusters: vec![
                0x0000, 0x0001, 0x0003, 0x0005, 0x0006, 0x0008, 0x0012, 0x0300, 0x0400, 0x0402,
                0x0403, 0x0405, 0x0406, 0x0500, 0x0702, 0x0b04, 0xef00,
            ],
        })?;
        match reply.as_slice() {
            // Для addEndpoint этот статус означает, что точка уже зарегистрирована.
            [0] | [EZSP_ERROR_INVALID_VALUE] => Ok(()),
            [status] => check(*status, "Регистрация конечной точки Zigbee"),
            _ => Err("Неверный ответ addEndpoint".into()),
        }
    }

    fn wait_for_network(&mut self) -> Result<Vec<u8>> {
        let deadline = Instant::now() + TIMEOUT;
        while !self.up && Instant::now() < deadline {
            self.poll()?;
        }
        if !self.up || self.call(Command::NetworkState)? != [2] {
            return Err("Координатор не подтвердил запуск сети".into());
        }
        self.call(Command::GetNetworkParameters)
    }

    fn read_ieee(&mut self) -> Result<u64> {
        let bytes = self.call(Command::GetEui64)?;
        let ieee = u64::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| "Некорректный адрес координатора")?,
        );
        if matches!(ieee, 0 | u64::MAX) {
            return Err("Нет адреса координатора".into());
        }
        Ok(ieee)
    }

    fn config(&mut self, config_id: u8) -> Result<u16> {
        let data = self.call(Command::GetConfigurationValue { config_id })?;
        let [0, a, b] = data.as_slice() else {
            return Err("Не удалось прочитать конфигурацию EZSP".into());
        };
        Ok(u16::from_le_bytes([*a, *b]))
    }

    fn coordinator_channel(data: &[u8]) -> Result<u8> {
        if data.len() != 22 || data[0] != 0 || data[1] != 1 || !(11..=26).contains(&data[13]) {
            return Err(
                "Не удалось подтвердить параметры сети. Создание новой сети отменено".into(),
            );
        }
        Ok(data[13])
    }

    fn status(&mut self, cmd: Command, what: &str) -> Result<()> {
        match self.call(cmd)?.as_slice() {
            [s] => check(*s, what),
            _ => Err("Некорректный ответ EZSP".into()),
        }
    }

    fn flush(&mut self) -> Result<()> {
        while let Some(bytes) = self.link.poll_transmit() {
            self.port.write_all(&bytes).map_err(io_err)?;
        }
        Ok(())
    }

    fn call(&mut self, cmd: Command) -> Result<Vec<u8>> {
        self.exchange(cmd.frame_id(), &cmd.encode(V8))
    }

    fn exchange(&mut self, id: u16, params: &[u8]) -> Result<Vec<u8>> {
        if self.failed {
            return Err("Связь с Zigbee прервана".into());
        }
        self.seq = self.seq.wrapping_add(1);
        let request = frame::encode(Format::Extended, self.seq, 0, id, params);
        self.failed = true;
        self.link
            .send(request, Instant::now())
            .map_err(|e| e.to_string())?;
        self.flush()?;
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some(data) = self.step(Some(id))? {
                self.failed = false;
                return Ok(data);
            }
        }
        Err(format!("Таймаут EZSP 0x{id:04x}"))
    }

    fn step(&mut self, expected: Option<u16>) -> Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 256];
        let n = self.port.read(&mut buf).map_err(io_err)?;
        let now = Instant::now();
        for b in &buf[..n] {
            match self.decoder.push(*b) {
                Some(Ok(f)) => self.link.handle_frame(f, now),
                Some(Err(e)) => self.link.handle_bad_frame(e, now),
                None => {}
            }
        }
        self.link.handle_timeout(now);
        self.flush()?;
        let mut reply = None;
        while let Some(ev) = self.link.poll_event() {
            let AshEvent::Data(data) = ev else {
                return Err("Модуль Zigbee потерял связь".into());
            };
            let h = frame::parse(&data, Format::Extended).map_err(|_| "Неверный заголовок EZSP")?;
            if !h.is_response() || h.truncated() || h.overflow() || h.control & 0x60 != 0 {
                return Err("Некорректный кадр EZSP".into());
            }
            if h.is_callback() {
                self.callback(h.frame_id, h.params)?;
            } else if Some(h.frame_id) == expected && h.seq == self.seq && reply.is_none() {
                reply = Some(h.params.to_vec());
            } else {
                return Err("Неожиданный ответ EZSP".into());
            }
        }
        Ok(reply)
    }

    fn callback(&mut self, id: u16, params: &[u8]) -> Result<()> {
        if !matches!(
            id,
            id::STACK_STATUS_HANDLER
                | id::INCOMING_MESSAGE_HANDLER
                | id::MESSAGE_SENT_HANDLER
                | id::TRUST_CENTER_JOIN_HANDLER
                | id::CHILD_JOIN_HANDLER
                | id::ZIGBEE_KEY_ESTABLISHMENT_HANDLER
        ) {
            return Ok(());
        }
        self.network_activity = true;
        let ev = Callback::decode(V8, id, params).map_err(|_| "Некорректное событие EZSP")?;
        let update = match ev {
            Callback::StackStatus { status } => match status.raw {
                0x90 => {
                    self.up = true;
                    return Ok(());
                }
                0x91 => return Err("Сеть Zigbee остановлена".into()),
                0x9d => {
                    self.permit_end = Some(Instant::now());
                    Update::Closed
                }
                _ => return Ok(()),
            },
            Callback::MessageSent {
                destination,
                tag,
                status,
                kind: 0,
                ..
            } => {
                self.delivery = Some((tag as u8, destination, status.raw as u8));
                return Ok(());
            }
            Callback::IncomingMessage {
                aps, info, payload, ..
            } if super::valid_incoming_len(params, &payload) => Update::Message(Message {
                src: info.sender,
                src_ep: aps.source_endpoint,
                dst_ep: aps.destination_endpoint,
                profile: aps.profile_id,
                cluster: aps.cluster_id,
                data: payload,
                lqi: info.last_hop_lqi,
            }),
            Callback::TrustCenterJoin {
                ieee, status: 2, ..
            } => Update::Left(ieee.0),
            Callback::TrustCenterJoin {
                node_id,
                ieee,
                status,
                decision,
                ..
            } if matches!(status, 0 | 1 | 3) && matches!(decision, 0 | 1) => Update::Announce {
                nwk: node_id,
                ieee: ieee.0,
                paired: status == 1,
            },
            Callback::TrustCenterJoin {
                status, decision, ..
            } => Update::JoinStatus(format!("TC status={status} decision={decision}")),
            // EMBER_TC_REQUESTER_VERIFY_KEY_SUCCESS (EmberZNet 6.10).
            Callback::ZigbeeKeyEstablishment {
                partner,
                status: 0x34,
            } => Update::Verified(partner.0),
            Callback::ZigbeeKeyEstablishment { status, .. } => {
                Update::JoinStatus(format!("key status={status}"))
            }
            Callback::ChildJoin {
                node_id,
                ieee,
                joining: false,
                ..
            } => {
                self.child_left = Some((node_id, ieee.0));
                return Ok(());
            }
            // Ассоциация дочернего узла предшествует решению центра доверия.
            Callback::ChildJoin {
                joining: true,
                node_id,
                ieee,
                ..
            } => {
                if self.permit_end.is_some_and(|end| end > Instant::now())
                    && (1..0xfff8).contains(&node_id)
                    && !matches!(ieee.0, 0 | u64::MAX)
                    && ieee.0 != self.ieee
                    && self.awaiting_child
                {
                    self.joining_child = Some(ieee.0);
                    self.awaiting_child = false;
                }
                Update::JoinStatus("ChildJoin received".into())
            }
            _ => return Ok(()),
        };
        if self.up && self.updates.len() < 128 {
            self.updates.push_back(update)
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Result<()> {
        if self.failed {
            return Err("Сеанс EZSP завершён".into());
        }
        self.failed = true;
        self.step(None)?;
        self.failed = false;
        if self.permit_end.is_some_and(|end| Instant::now() >= end) {
            self.restore_join_policy()?;
            if !self.updates.iter().any(|u| matches!(u, Update::Closed)) {
                self.updates.push_back(Update::Closed);
            }
        } else if let Some(addr) = self.joining_child.take()
            && let Err(e) = self.prepare_join(addr)
        {
            self.updates
                .push_back(Update::JoinStatus(format!("join preparation failed: {e}")));
            self.permit(0)?;
            self.updates.push_back(Update::Closed);
        }
        Ok(())
    }
    pub fn failed(&self) -> bool {
        self.failed
    }
    pub fn next_update(&mut self) -> Option<Update> {
        self.updates.pop_front()
    }

    fn read_policy(&mut self, policy_id: u8) -> Result<u8> {
        // EZSP v8 getPolicy отсутствует в Command версии 0.5.
        match self.exchange(0x56, &[policy_id])?.as_slice() {
            [0, decision] => Ok(*decision),
            _ => Err("Не удалось прочитать политику центра доверия".into()),
        }
    }

    fn set_policy(&mut self, policy_id: u8, decision: u8) -> Result<()> {
        self.status(
            Command::SetPolicy {
                policy_id,
                decision,
            },
            "Политика центра доверия",
        )?;
        if self.read_policy(policy_id)? != decision {
            return Err("Политика центра доверия не подтверждена".into());
        }
        Ok(())
    }

    fn restore_join_policy(&mut self) -> Result<()> {
        self.awaiting_child = false;
        self.joining_child = None;
        // Отказ одной настройки не должен препятствовать восстановлению другой.
        let mut errors = Vec::new();
        for (id, name, saved) in [
            (
                policy::TC_KEY_REQUEST,
                "TC_KEY_REQUEST",
                self.restore_request,
            ),
            (
                policy::TRUST_CENTER,
                "TRUST_CENTER_POLICY",
                self.restore_policy,
            ),
        ] {
            let Some(value) = saved else { continue };
            if let Err(e) = self.set_policy(id, value) {
                errors.push(format!("{name}: {e}"));
                continue;
            }
            if id == policy::TC_KEY_REQUEST {
                self.restore_request = None;
            } else {
                self.restore_policy = None;
            }
            self.updates
                .push_back(Update::JoinStatus(format!("{name} restored")));
        }
        if !errors.is_empty() {
            return Err(format!(
                "Не восстановлены политики Zigbee: {}",
                errors.join(", ")
            ));
        }
        self.permit_end = None;
        Ok(())
    }

    /// Вызывается владельцем UART перед освобождением порта.
    pub fn close_joining(&mut self) -> Result<()> {
        if self.permit_end.is_none() {
            return Ok(());
        }
        self.permit(0)
    }

    fn prepare_join(&mut self, addr: u64) -> Result<()> {
        let current = self.read_policy(policy::TC_KEY_REQUEST)?;
        self.updates
            .push_back(Update::JoinStatus(format!("TC_KEY_REQUEST={current:#04x}")));
        if !(0x50..=0x52).contains(&current) {
            return Err("Неизвестная политика запросов".into());
        }
        self.transient(addr)?;
        if current == decision::DENY_TC_KEY_REQUESTS {
            self.restore_request = Some(current);
            self.set_policy(
                policy::TC_KEY_REQUEST,
                decision::ALLOW_TC_KEY_REQUEST_AND_GENERATE_NEW_KEY,
            )?;
            self.updates
                .push_back(Update::JoinStatus("TC_KEY_REQUEST enabled".into()));
        }
        Ok(())
    }

    pub fn permit(&mut self, seconds: u8) -> Result<()> {
        let duration = seconds.min(90);
        if duration == 0 {
            let deadline = self.permit_end;
            let result = self.status(Command::PermitJoining { duration }, "Остановка сопряжения");
            self.restore_join_policy()?;
            // При отказе NCP поиск может продолжаться до исходного срока.
            if result.is_err() {
                self.permit_end = deadline;
            }
            return result;
        }
        if self.permit_end.is_some() {
            return Err("Поиск уже запущен".into());
        }
        let original = self.read_policy(policy::TRUST_CENTER)?;
        if original
            & !(tc_decision::ALLOW_JOINS
                | tc_decision::IGNORE_UNSECURED_REJOINS
                | tc_decision::ALLOW_UNSECURED_REJOINS)
            != 0
        {
            return Err("Политика центра доверия несовместима с обычным поиском".into());
        }
        self.updates.push_back(Update::JoinStatus(format!(
            "TRUST_CENTER_POLICY={original:#04x}"
        )));
        self.open_join(duration, original)
    }

    fn transient(&mut self, addr: u64) -> Result<()> {
        let timeout = self.config(config::TRANSIENT_KEY_TIMEOUT_S)?;
        if !(1..=300).contains(&timeout) {
            return Err("Время действия временного ключа вне диапазона 1–300 секунд".into());
        }
        self.status(
            Command::AddTransientLinkKey {
                ieee: zigbee_primitives::Ieee(addr),
                key: zigbee_primitives::Key::ZIGBEE_ALLIANCE_09,
            },
            "Временный ключ Zigbee",
        )?;
        self.updates.push_back(Update::JoinStatus(format!(
            "transient key lifetime={timeout}s"
        )));
        Ok(())
    }

    fn open_join(&mut self, duration: u8, original: u8) -> Result<()> {
        let active = original | tc_decision::ALLOW_JOINS;
        self.permit_end = Some(Instant::now() + Duration::from_secs(duration.into()));
        if active != original {
            self.restore_policy = Some(original);
            if let Err(e) = self.set_policy(policy::TRUST_CENTER, active) {
                self.restore_join_policy()?;
                return Err(e);
            }
        }
        // За одно окно поиска подготавливаем ключ только для первого дочернего узла.
        self.awaiting_child = true;
        if let Err(e) = self.status(Command::PermitJoining { duration }, "Сопряжение Zigbee")
        {
            self.restore_join_policy()?;
            return Err(e);
        }
        Ok(())
    }

    fn queue_unicast(
        &mut self,
        nwk: u16,
        ep: u8,
        profile: u16,
        cluster: u16,
        payload: &[u8],
    ) -> Result<u8> {
        if !(1..0xfff8).contains(&nwk)
            || payload.len() > 180
            || payload.is_empty()
            || (profile == 0) != (ep == 0)
        {
            return Err("Неверный адрес или размер сообщения Zigbee".into());
        }
        let aps = ApsFrame {
            profile_id: profile,
            cluster_id: cluster,
            source_endpoint: if profile == 0 { 0 } else { HA_ENDPOINT },
            destination_endpoint: ep,
            options: aps_option::RETRY | aps_option::ENABLE_ROUTE_DISCOVERY,
            ..Default::default()
        };
        let tag = self.seq.wrapping_add(1);
        self.delivery = None;
        let reply = self.call(Command::SendUnicast {
            kind: 0,
            destination: nwk,
            aps,
            tag: tag.into(),
            payload: payload.to_vec(),
        })?;
        let [status, _] = reply.as_slice() else {
            return Err("Неверный ответ sendUnicast".into());
        };
        check(*status, "Отправка Zigbee")?;
        Ok(tag)
    }

    pub fn send(
        &mut self,
        nwk: u16,
        ep: u8,
        profile: u16,
        cluster: u16,
        payload: &[u8],
    ) -> Result<()> {
        let tag = self.queue_unicast(nwk, ep, profile, cluster, payload)?;
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Some((t, d, s)) = self.delivery.take()
                && t == tag
                && d == nwk
            {
                return check(s, "Доставка Zigbee");
            }
            self.poll()?;
        }
        Err("Нет подтверждения доставки Zigbee".into())
    }

    /// Подтверждение доставки APS не означает, что устройство вышло из сети.
    /// Ждём DEVICE_LEFT от центра доверия либо одновременно успешный ответ
    /// Mgmt_Leave и удаление именно этого дочернего узла из таблицы координатора.
    pub fn leave(&mut self, nwk: u16, ieee: u64) -> Result<()> {
        if matches!(ieee, 0 | u64::MAX) || ieee == self.ieee {
            return Err("Неверный адрес удаляемого устройства".into());
        }
        let seq = self.seq.wrapping_add(1);
        let mut request = vec![seq];
        request.extend(ieee.to_le_bytes());
        request.push(0); // без повторного входа и без удаления дочерних устройств
        let skip = self.updates.len();
        self.child_left = None;
        // Узел может покинуть сеть до APS ACK. После принятия команды
        // радиомодулем ждём подтверждения выхода независимо от MessageSent.
        self.queue_unicast(nwk, 0, 0, 0x0034, &request)?;
        let deadline = Instant::now() + 2 * TIMEOUT;
        let mut accepted = false;
        loop {
            for update in self.updates.iter().skip(skip) {
                match update {
                    Update::Left(id) if *id == ieee => return Ok(()),
                    Update::Message(m)
                        if m.profile == 0
                            && m.cluster == 0x8034
                            && m.src == nwk
                            && m.data.len() == 2
                            && m.data[0] == seq =>
                    {
                        check(m.data[1], "Запрос выхода из сети")?;
                        accepted = true;
                    }
                    _ => {}
                }
            }
            if accepted && self.child_left == Some((nwk, ieee)) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(if accepted {
                    "Запрос принят, но выход устройства из сети не подтверждён"
                } else {
                    "Нет подтверждения выхода устройства из сети"
                }
                .into());
            }
            self.poll()?;
        }
    }

    /// ZDO с отдельной проверкой отправителя, кластера, TSN и запрошенного адреса.
    pub fn describe(&mut self, nwk: u16, ep: Option<u8>) -> Result<Vec<u8>> {
        self.zdo(nwk, if ep.is_some() { 4 } else { 5 }, ep)
    }

    pub fn identify(&mut self, nwk: u16) -> Result<u64> {
        if !(1..0xfff8).contains(&nwk) {
            return Err("Неверный адрес Zigbee".into());
        }
        let data = self.call(Command::LookupEui64ByNodeId { node_id: nwk })?;
        if data.len() == 9 && data[0] == 0 {
            let ieee = u64::from_le_bytes(data[1..].try_into().unwrap());
            if !matches!(ieee, 0 | u64::MAX) {
                return Ok(ieee);
            }
        }
        let data = self.zdo(nwk, 1, None)?;
        if data.len() < 12 {
            return Err("Нет IEEE-адреса Zigbee".into());
        }
        Ok(u64::from_le_bytes(data[2..10].try_into().unwrap()))
    }

    fn zdo(&mut self, nwk: u16, cluster: u16, ep: Option<u8>) -> Result<Vec<u8>> {
        let seq = self.seq.wrapping_add(1);
        let mut request = vec![seq];
        request.extend(nwk.to_le_bytes());
        if cluster == 1 {
            request.extend([0, 0]);
        }
        if let Some(ep) = ep {
            request.push(ep)
        }
        let skip = self.updates.len();
        self.send(nwk, 0, 0, cluster, &request)?;
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            let found = self
                .updates
                .iter()
                .enumerate()
                .skip(skip)
                .find_map(|(i, ev)| {
                    let Update::Message(m) = ev else { return None };
                    (m.profile == 0
                        && m.cluster == (cluster | 0x8000)
                        && m.src == nwk
                        && m.data.first() == Some(&seq))
                    .then_some(i)
                });
            if let Some(i) = found
                && let Some(Update::Message(m)) = self.updates.remove(i)
            {
                let offset = if cluster == 1 { 10 } else { 2 };
                if m.data.get(1) != Some(&0)
                    || m.data.get(offset..offset + 2) != Some(nwk.to_le_bytes().as_slice())
                {
                    return Err("Устройство отклонило запрос ZDO".into());
                }
                return Ok(m.data);
            }
            self.poll()?;
        }
        Err("Нет ответа ZDO".into())
    }
}
