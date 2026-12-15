//! [`Dongle`](super::Dongle) for the PY32 USB radio dongle.

use std::time::Duration;

use crate::engine::BoxError;

impl super::Dongle for bleriot_py32dongle::Dongle {
    fn send(&self, dst: [u8; 4], payload: &[u8]) -> Result<(), BoxError> {
        Ok(bleriot_py32dongle::Dongle::send(self, dst, payload)?)
    }

    fn receive(&self, buf: &mut [u8]) -> Result<Option<usize>, BoxError> {
        Ok(self.receive_with_error(buf)?)
    }

    fn reply_guard(&self) -> Duration {
        bleriot_py32dongle::Dongle::reply_guard(self)
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        bleriot_py32dongle::Dongle::wait_ready(self, timeout)
    }

    fn close(&self) -> Result<(), BoxError> {
        Ok(bleriot_py32dongle::Dongle::close(self)?)
    }
}
