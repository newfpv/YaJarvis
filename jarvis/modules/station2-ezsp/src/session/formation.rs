//! Первичный запуск координатора без сохранённой сети.
use super::{Result, Session};
use std::io::{Read, Write};
use zigbee_ezsp::{
    Command,
    ids::{policy, security, tc_decision},
    types::{InitialSecurityState, NetworkParameters},
};
use zigbee_primitives::{ExtPanId, Key};

const NOT_JOINED: u8 = 0x93;
const CHANNEL: u8 = 15;
const UNCONFIRMED: &str = "Отсутствие сохранённой сети Zigbee не подтверждено. Создание отменено";

// При ошибке EZSP поля параметров могут быть неопределёнными. Любые признаки
// прежней роли, канала или идентификаторов сети запрещают создание.
pub(super) fn empty_parameters(data: &[u8]) -> bool {
    data.len() == 22
        && data[0] == NOT_JOINED
        && data[1] == 0
        && (data[2..10] == [0; 8] || data[2..10] == [0xff; 8])
        && matches!(&data[10..12], [0, 0] | [0xff, 0xff])
        && matches!(data[13], 0 | 0xff)
        && data[14] == 0
        && matches!(&data[15..17], [0, 0] | [0xff, 0xff])
        && data[17] == 0
}

fn new_parameters() -> Result<(NetworkParameters, InitialSecurityState)> {
    let mut network_key = Key::default();
    let mut extended_pan_id = [0; 8];
    let mut pan_id = [0; 2];
    for bytes in [&mut network_key.0[..], &mut extended_pan_id, &mut pan_id] {
        getrandom::fill(bytes).map_err(|_| "Недоступен системный генератор случайных чисел")?;
    }
    let extended_pan_id = u64::from_le_bytes(extended_pan_id);
    let pan_id = u16::from_le_bytes(pan_id);
    if matches!(extended_pan_id, 0 | u64::MAX)
        || pan_id == u16::MAX
        || network_key.0 == [0; 16]
        || network_key.0 == [0xff; 16]
    {
        return Err("Недопустимые параметры новой сети Zigbee".into());
    }
    let parameters = NetworkParameters {
        extended_pan_id: ExtPanId(extended_pan_id),
        pan_id,
        radio_channel: CHANNEL,
        channels: 1 << CHANNEL,
        ..Default::default()
    };
    let security = InitialSecurityState {
        bitmask: security::TRUST_CENTER_GLOBAL_LINK_KEY
            | security::HAVE_PRECONFIGURED_KEY
            | security::HAVE_NETWORK_KEY
            | security::REQUIRE_ENCRYPTED_KEY,
        preconfigured_key: Key::ZIGBEE_ALLIANCE_09,
        network_key,
        ..Default::default()
    };
    Ok((parameters, security))
}

impl<P: Read + Write> Session<P> {
    pub(super) fn form_if_empty(&mut self, before_init: &[u8]) -> Result<()> {
        // NO_NETWORK сразу после RSTACK возможен и у настроенного координатора.
        // Решение принимаем только после штатной попытки восстановления.
        if self.network_activity || self.call(Command::NetworkInit { bitmask: 0 })? != [NOT_JOINED]
        {
            return Err(UNCONFIRMED.into());
        }
        self.ieee = self.read_ieee()?;
        let trust_center = self.read_policy(policy::TRUST_CENTER)?;
        if trust_center & !(tc_decision::ALLOW_JOINS | tc_decision::IGNORE_UNSECURED_REJOINS) != 0 {
            return Err("Неподдерживаемая политика центра доверия Zigbee".into());
        }
        if self.call(Command::GetNodeId)? != [0xff, 0xff]
            || self.call(Command::GetNetworkParameters)? != before_init
            || self.call(Command::NetworkState)? != [0]
            || self.network_activity
        {
            return Err(UNCONFIRMED.into());
        }

        let (parameters, state) = new_parameters()?;
        self.status(
            Command::SetInitialSecurityState { state },
            "Настройка защиты сети Zigbee",
        )?;
        if self.network_activity {
            return Err(UNCONFIRMED.into());
        }
        self.status(Command::FormNetwork { parameters }, "Создание сети Zigbee")?;
        let active = self.wait_for_network()?;
        if Self::coordinator_channel(&active)? != parameters.radio_channel
            || active[2..10] != parameters.extended_pan_id.to_le_bytes()
            || active[10..12] != parameters.pan_id.to_le_bytes()
            || self.call(Command::GetNodeId)? != [0, 0]
            || !self.up
        {
            return Err("Координатор не подтвердил параметры созданной сети".into());
        }
        self.channel = parameters.radio_channel;
        Ok(())
    }
}
