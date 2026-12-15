//! PAN211x register access over an MCP2210 SPI transport.
//!
//! The PAN211x 3-wire register protocol sends the access byte `reg << 1` for a
//! read and `reg << 1 | 1` for a write, then the data bytes. Each operation is
//! one chip-select assertion, which is one MCP2210 transfer.

use std::sync::Arc;

use super::TransportError;

/// The SPI transaction that the register layer needs. [`bleriot_mcp2210::Device`]
/// implements it; tests use fakes.
pub(super) trait Transport: Send {
    /// Clocks out `tx` and returns the bytes clocked in at the same time (one
    /// received byte for each transmitted byte) in one chip-select assertion.
    fn transfer(&mut self, tx: &[u8]) -> Result<Vec<u8>, bleriot_mcp2210::Error>;
}

impl Transport for bleriot_mcp2210::Device {
    fn transfer(&mut self, tx: &[u8]) -> Result<Vec<u8>, bleriot_mcp2210::Error> {
        bleriot_mcp2210::Device::transfer(self, tx)
    }
}

/// [`pan211x::Registers`] over an MCP2210 transport.
///
/// The driver's receive operation reports a register failure as "no packet",
/// so the adapter also keeps the first transport error for the dongle.
pub(super) struct McpRegisters<T> {
    transport: T,
    error: Option<TransportError>,
}

impl<T: Transport> McpRegisters<T> {
    pub(super) fn new(transport: T) -> Self {
        McpRegisters {
            transport,
            error: None,
        }
    }

    pub(super) fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Returns and clears the first transport error since the previous call.
    pub(super) fn take_error(&mut self) -> Option<TransportError> {
        self.error.take()
    }

    fn transfer(&mut self, tx: &[u8]) -> Result<Vec<u8>, TransportError> {
        self.transport.transfer(tx).map_err(|err| {
            let err = Arc::new(err);
            self.error.get_or_insert_with(|| err.clone());
            err
        })
    }
}

impl<T: Transport> pan211x::Registers for McpRegisters<T> {
    type Error = TransportError;

    // The register value arrives during the trailing dummy byte.
    fn read(&mut self, reg: u8) -> Result<u8, TransportError> {
        let rx = self.transfer(&[reg << 1, 0x00])?;
        Ok(rx.last().copied().unwrap_or_default())
    }

    fn write(&mut self, reg: u8, value: u8) -> Result<(), TransportError> {
        self.transfer(&[reg << 1 | 1, value]).map(drop)
    }

    fn write_buffer(&mut self, reg: u8, data: &[u8]) -> Result<(), TransportError> {
        let mut tx = Vec::with_capacity(data.len() + 1);
        tx.push(reg << 1 | 1);
        tx.extend_from_slice(data);
        self.transfer(&tx).map(drop)
    }

    fn read_buffer(&mut self, reg: u8, buf: &mut [u8]) -> Result<(), TransportError> {
        let mut tx = vec![0; buf.len() + 1];
        tx[0] = reg << 1;
        let rx = self.transfer(&tx)?;
        let data = rx.get(1..).unwrap_or_default();
        let len = data.len().min(buf.len());
        buf[..len].copy_from_slice(&data[..len]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pan211x::Registers;
    use std::collections::HashMap;

    // Records transmitted buffers and returns canned receive data, keyed by the access byte.
    #[derive(Default)]
    struct FakeTransport {
        sent: Vec<Vec<u8>>,
        fail: bool,
        rx: HashMap<u8, Vec<u8>>,
    }

    impl Transport for FakeTransport {
        fn transfer(&mut self, tx: &[u8]) -> Result<Vec<u8>, bleriot_mcp2210::Error> {
            self.sent.push(tx.to_vec());
            if self.fail {
                return Err(bleriot_mcp2210::Error::CommandTimeout);
            }
            let mut out = vec![0; tx.len()];
            if let Some(canned) = self.rx.get(&tx[0]) {
                out[..canned.len()].copy_from_slice(canned);
            }
            Ok(out)
        }
    }

    #[test]
    fn preserves_transport_error() {
        let mut registers = McpRegisters::new(FakeTransport {
            fail: true,
            ..FakeTransport::default()
        });
        let err = registers.read(0x01).unwrap_err();
        assert!(matches!(*err, bleriot_mcp2210::Error::CommandTimeout));
        let kept = registers.take_error().expect("error not kept");
        assert!(Arc::ptr_eq(&kept, &err));
        assert!(
            registers.take_error().is_none(),
            "second take_error returned an error"
        );
    }

    #[test]
    fn keeps_first_error() {
        let mut registers = McpRegisters::new(FakeTransport {
            fail: true,
            ..FakeTransport::default()
        });
        let first = registers.write(0x01, 1).unwrap_err();
        registers.write(0x02, 2).unwrap_err();
        assert!(Arc::ptr_eq(&registers.take_error().unwrap(), &first));
    }

    #[test]
    fn read() {
        let transport = FakeTransport {
            rx: HashMap::from([(0x3A << 1, vec![0x00, 0x5C])]),
            ..FakeTransport::default()
        };
        let mut registers = McpRegisters::new(transport);
        assert_eq!(registers.read(0x3A).unwrap(), 0x5C);
        assert_eq!(registers.transport.sent, [vec![0x3A << 1, 0x00]]);
    }

    #[test]
    fn write() {
        let mut registers = McpRegisters::new(FakeTransport::default());
        registers.write(0x12, 0xAB).unwrap();
        assert_eq!(registers.transport.sent, [vec![0x12 << 1 | 1, 0xAB]]);
    }

    #[test]
    fn write_buffer() {
        let mut registers = McpRegisters::new(FakeTransport::default());
        registers.write_buffer(0x20, &[1, 2, 3]).unwrap();
        assert_eq!(registers.transport.sent, [vec![0x20 << 1 | 1, 1, 2, 3]]);
    }

    #[test]
    fn read_buffer() {
        let transport = FakeTransport {
            rx: HashMap::from([(0x20 << 1, vec![0x00, 0xDE, 0xAD, 0xBE])]),
            ..FakeTransport::default()
        };
        let mut registers = McpRegisters::new(transport);
        let mut buf = [0; 3];
        registers.read_buffer(0x20, &mut buf).unwrap();
        assert_eq!(buf, [0xDE, 0xAD, 0xBE]);
        assert_eq!(registers.transport.sent, [vec![0x20 << 1, 0, 0, 0]]);
    }
}
