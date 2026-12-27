//! Únicas chamadas `unsafe` do projeto: três ioctls sem invólucro seguro nas
//! bibliotecas usadas. Cada uma opera apenas sobre memória local desta função.
#![allow(unsafe_code)]

use std::{
    io,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
};

/// `_IOW('E', 0x90, int)`
const EVIOCGRAB: libc::c_ulong = 0x4004_4590;
/// `_IOR('H', 212, int)`
const HCIGETCONNLIST: libc::c_ulong = 0x8004_48d4;

const LE_LINK: u8 = 0x80;
const LM_ENCRYPT: u32 = 0x0004;
const BT_CONNECTED: u16 = 1;

/// Captura exclusiva de um dispositivo de entrada. Diferente de
/// `evdev::RawDevice::grab`, dura até o arquivo ser fechado.
pub fn grab_input(fd: impl AsFd) -> io::Result<()> {
    // SAFETY: EVIOCGRAB recebe um inteiro por valor e não acessa memória do
    // processo; o descritor é válido enquanto `fd` estiver emprestado.
    let result = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), EVIOCGRAB, 1 as libc::c_int) };
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Um enlace Bluetooth LE ativo, segundo o kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeLink {
    pub address: String,
    pub encrypted: bool,
}

const MAX_LINKS: usize = 32;
const HEADER: usize = 4;
/// `struct hci_conn_info`: handle u16, bdaddr [u8; 6], type u8, out u8,
/// state u16, link_mode u32.
const ENTRY: usize = 16;

/// Lista os enlaces LE do adaptador `hciN`. Não exige privilégios.
///
/// O BlueZ não informa se um enlace está criptografado; sem esta verificação,
/// um dispositivo que falsificasse o endereço do tablet poderia receber teclas.
pub fn le_links(adapter: u16) -> io::Result<Vec<LeLink>> {
    // SAFETY: `socket` não recebe ponteiros.
    let raw = unsafe {
        libc::socket(
            libc::AF_BLUETOOTH,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            1, /* BTPROTO_HCI */
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` acabou de ser criado, é válido e não tem outro dono.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };

    // Alinhado em 4 bytes, como `struct hci_conn_list_req`.
    let mut buffer = [0u32; (HEADER + MAX_LINKS * ENTRY) / 4];
    let [a0, a1] = adapter.to_ne_bytes();
    let [n0, n1] = (MAX_LINKS as u16).to_ne_bytes();
    buffer[0] = u32::from_ne_bytes([a0, a1, n0, n1]);
    // SAFETY: o kernel escreve no máximo `conn_num` (MAX_LINKS) entradas de 16
    // bytes após o cabeçalho de 4, exatamente o tamanho de `buffer`.
    let result = unsafe { libc::ioctl(socket.as_raw_fd(), HCIGETCONNLIST, buffer.as_mut_ptr()) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
    Ok(parse_links(&bytes))
}

fn parse_links(bytes: &[u8]) -> Vec<LeLink> {
    let count = u16::from_ne_bytes([bytes[2], bytes[3]]) as usize;
    bytes[HEADER..]
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .take(count)
        .filter(|e| e[8] == LE_LINK && u16::from_ne_bytes([e[10], e[11]]) == BT_CONNECTED)
        .map(|e| LeLink {
            address: e[2..8].iter().rev().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"),
            encrypted: u32::from_ne_bytes([e[12], e[13], e[14], e[15]]) & LM_ENCRYPT != 0,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_connected_le_links() {
        let mut bytes = vec![0, 0];
        bytes.extend(3u16.to_ne_bytes());
        let mut entry = |kind: u8, state: u16, mode: u32| {
            bytes.extend(64u16.to_ne_bytes());
            bytes.extend([0x55, 0x44, 0x33, 0x22, 0x11, 0xaa, kind, 0]);
            bytes.extend(state.to_ne_bytes());
            bytes.extend(mode.to_ne_bytes());
        };
        entry(LE_LINK, 1, 0x0006);
        entry(0x01, 1, 0x0006); // BR/EDR: fone de ouvido, por exemplo
        entry(LE_LINK, 1, 0x0002);
        entry(LE_LINK, 1, 0x0004); // além de conn_num: lixo
        let address = "AA:11:22:33:44:55".to_owned();
        assert_eq!(
            parse_links(&bytes),
            [
                LeLink { address: address.clone(), encrypted: true },
                LeLink { address, encrypted: false },
            ]
        );
    }
}
