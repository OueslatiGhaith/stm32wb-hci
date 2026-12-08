//! Executing commands by calling the STM32WBA BLE stack functions directly.
//!
//! STM32CubeWBA ships its BLE stack as a library that declares one C function
//! per command, such as `aci_gap_init` or `hci_le_set_advertising_parameters`.
//! With the `direct` feature, every command the selected stack implements
//! also implements [`Direct`], whose [`call`](Direct::call) passes the
//! command's parameters to that function and decodes what it writes back,
//! instead of encoding an HCI packet for the stack to parse.
//!
//! The calls are generated from the catalog's extracted C ABI signatures:
//! each function takes the command's parameters in order, followed by
//! pointers to its return parameters after the status, except those that
//! echo a parameter.
//!
//! Besides the commands generated from resolved catalog layouts, bt-hci's
//! `LeSetExtScanParams`, `LeExtCreateConn`, `LeExtCreateConnV2` (which write
//! one parameter set per PHY selected), and `LeSetPeriodicAdvSubeventData`
//! (whose subevent list has variable-length entries) implement [`Direct`]
//! here, using the exact C prototypes extracted into the catalog.

use bt_hci::param::Status;

/// A command the STM32WBA BLE stack executes when its function is called.
pub trait Direct: bt_hci::cmd::Cmd {
    /// The return parameters for a command completing with Command Complete,
    /// `()` for one completing with Command Status.
    type Output;

    /// Call the stack function executing this command.
    ///
    /// # Safety
    ///
    /// The BLE stack must be initialized, and no other call into it may run
    /// until this one returns.
    unsafe fn call(&self) -> Result<Self::Output, Error>;
}

/// Why a direct call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Error {
    /// The stack returned an error status.
    Hci(bt_hci::param::Error),
    /// The parameters do not have the layout the function takes, or the
    /// stack wrote back more than the return parameters hold. The function
    /// is not called in the first case.
    Invalid,
}

impl From<bt_hci::param::Error> for Error {
    fn from(error: bt_hci::param::Error) -> Self {
        Self::Hci(error)
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Hci(error) => write!(f, "{error}"),
            Self::Invalid => f.write_str("invalid direct-call parameter or return layout"),
        }
    }
}

impl core::error::Error for Error {}

#[doc(hidden)]
pub mod __private {
    //! What the generated [`Direct`](super::Direct) implementations call.

    use core::mem::MaybeUninit;

    use bt_hci::{FromHciBytes, WriteHci};

    pub use super::Error;

    /// The status a stack function returned, as a result.
    #[inline]
    pub fn status(status: u8) -> Result<(), Error> {
        super::Status::from(status).to_result().map_err(Error::Hci)
    }

    /// Encode a fixed-width value into an `N`-byte little-endian array.
    #[inline]
    pub fn to_fixed_bytes<const N: usize, T: WriteHci>(value: &T) -> Result<[u8; N], Error> {
        let mut buf = [0u8; N];
        let mut writer = &mut buf[..];
        value.write_hci(&mut writer).map_err(|_| Error::Invalid)?;
        if !writer.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(buf)
    }

    struct UninitWriter<'a> {
        buf: &'a mut [MaybeUninit<u8>],
        pos: usize,
    }

    impl embedded_io::ErrorType for UninitWriter<'_> {
        type Error = embedded_io::SliceWriteError;
    }

    impl embedded_io::Write for UninitWriter<'_> {
        #[inline]
        fn write(&mut self, bytes: &[u8]) -> Result<usize, Self::Error> {
            let end = self
                .pos
                .checked_add(bytes.len())
                .ok_or(embedded_io::SliceWriteError::Full)?;
            let dst = self
                .buf
                .get_mut(self.pos..end)
                .ok_or(embedded_io::SliceWriteError::Full)?;
            // SAFETY: `MaybeUninit<u8>` has the same layout as `u8`, and
            // `bytes` and `dst` cannot overlap.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    dst.as_mut_ptr().cast::<u8>(),
                    bytes.len(),
                );
            }
            self.pos = end;
            Ok(bytes.len())
        }

        #[inline]
        fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    /// Encode a union alternative into `buf`, zeroing any unused tail bytes so
    /// a C callee reading `sizeof(union)` never observes uninitialized memory.
    #[inline]
    pub fn encode_union<const N: usize, T: WriteHci>(
        value: &T,
        buf: &mut [u8; N],
    ) -> Result<*const u8, Error> {
        buf.fill(0);
        let mut writer = &mut buf[..];
        value.write_hci(&mut writer).map_err(|_| Error::Invalid)?;
        Ok(buf.as_ptr())
    }

    /// Encode `values` of wire width `width` into the prefix of `buf`,
    /// returning a pointer to the initialized bytes without zero-initializing
    /// the unused tail.
    #[inline]
    pub fn encode_slice<T: WriteHci>(
        values: &[T],
        width: usize,
        buf: &mut [MaybeUninit<u8>],
    ) -> Result<*const u8, Error> {
        let total = values.len().checked_mul(width).ok_or(Error::Invalid)?;
        let dst = buf.get_mut(..total).ok_or(Error::Invalid)?;
        let mut writer = UninitWriter { buf: dst, pos: 0 };
        for value in values {
            value.write_hci(&mut writer).map_err(|_| Error::Invalid)?;
        }
        if writer.pos != total {
            return Err(Error::Invalid);
        }
        Ok(buf.as_ptr().cast::<u8>())
    }

    /// Decode `count` consecutive `width`-byte elements written by a direct C
    /// call into `buf`, initializing the first `count` slots of `out`.
    ///
    /// # Safety
    ///
    /// The first `count * width` bytes of `buf` must have been initialized by
    /// the stack function.
    #[inline]
    pub unsafe fn decode_bounded_into<
        T: Copy + for<'de> FromHciBytes<'de>,
        const MAX_LEN: usize,
    >(
        out: &mut [MaybeUninit<T>; MAX_LEN],
        buf: &[MaybeUninit<u8>],
        count: usize,
        width: usize,
    ) -> Result<(), Error> {
        let dst = out.get_mut(..count).ok_or(Error::Invalid)?;
        let total = count.checked_mul(width).ok_or(Error::Invalid)?;
        let slice = buf.get(..total).ok_or(Error::Invalid)?;
        // SAFETY: Caller guarantees the first `total` bytes are initialized.
        let mut rest =
            unsafe { core::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), total) };
        for slot in dst {
            let (element, next) = T::from_hci_bytes(rest).map_err(|_| Error::Invalid)?;
            slot.write(element);
            rest = next;
        }
        if !rest.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// Decode `count` little-endian scalars written by a direct C call into
    /// `buf`, initializing the first `count` slots of `out`.
    ///
    /// # Safety
    ///
    /// The first `count` elements of `buf` must have been initialized by the
    /// stack function.
    #[inline]
    pub unsafe fn decode_bounded_scalars_into<
        S: Copy,
        T: Copy + for<'de> FromHciBytes<'de>,
        const N: usize,
        const MAX_LEN: usize,
    >(
        out: &mut [MaybeUninit<T>; MAX_LEN],
        buf: &[MaybeUninit<S>],
        count: usize,
        to_le_bytes: fn(S) -> [u8; N],
    ) -> Result<(), Error> {
        let dst = out.get_mut(..count).ok_or(Error::Invalid)?;
        let slice = buf.get(..count).ok_or(Error::Invalid)?;
        for (dst_slot, src_slot) in dst.iter_mut().zip(slice) {
            // SAFETY: Caller guarantees the first `count` slots are initialized.
            let raw = unsafe { src_slot.assume_init() };
            let bytes = to_le_bytes(raw);
            let value = T::from_hci_bytes_complete(&bytes).map_err(|_| Error::Invalid)?;
            dst_slot.write(value);
        }
        Ok(())
    }

    /// Decode a fixed array of little-endian scalars into `[T; LEN]`.
    #[inline]
    pub fn decode_scalar_array<
        S: Copy,
        T: Copy + for<'de> FromHciBytes<'de>,
        const W: usize,
        const LEN: usize,
    >(
        values: &[S; LEN],
        to_le_bytes: fn(S) -> [u8; W],
    ) -> Result<[T; LEN], Error> {
        let mut out = [const { MaybeUninit::<T>::uninit() }; LEN];
        for (dst, &src) in out.iter_mut().zip(values) {
            let bytes = to_le_bytes(src);
            let value = T::from_hci_bytes_complete(&bytes).map_err(|_| Error::Invalid)?;
            dst.write(value);
        }
        // SAFETY: Every slot of `out` was initialized above, and `T: Copy`.
        Ok(unsafe { out.as_ptr().cast::<[T; LEN]>().read() })
    }

    /// Reads a command's parameters, as bt-hci encodes them, member by member.
    pub struct Reader<'a> {
        rest: &'a [u8],
    }

    impl<'a> Reader<'a> {
        /// Encode `params` into `buf`.
        #[inline]
        pub fn new<P: WriteHci + ?Sized>(buf: &'a mut [u8], params: &P) -> Result<Self, Error> {
            let len = params.size();
            let buf = buf.get_mut(..len).ok_or(Error::Invalid)?;
            params.write_hci(&mut *buf).map_err(|_| Error::Invalid)?;
            Ok(Self { rest: buf })
        }

        /// The next `len` bytes.
        #[inline]
        pub fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
            if len > self.rest.len() {
                return Err(Error::Invalid);
            }
            let (taken, rest) = self.rest.split_at(len);
            self.rest = rest;
            Ok(taken)
        }

        /// The next `N` bytes.
        #[inline]
        pub fn array<const N: usize>(&mut self) -> Result<&'a [u8; N], Error> {
            self.take(N)?.try_into().map_err(|_| Error::Invalid)
        }

        /// Succeeds if every byte was read.
        #[inline]
        pub fn finish(self) -> Result<(), Error> {
            if self.rest.is_empty() {
                Ok(())
            } else {
                Err(Error::Invalid)
            }
        }
    }

    /// Element `index` of a little-endian array of `N`-byte integers.
    #[inline]
    pub fn element<const N: usize>(bytes: &[u8], index: usize) -> [u8; N] {
        let mut value = [0; N];
        value.copy_from_slice(&bytes[index * N..][..N]);
        value
    }

    /// The number of elements `count` names, if at most `capacity`.
    #[inline]
    pub fn count(count: impl TryInto<usize>, capacity: usize) -> Result<usize, Error> {
        match count.try_into() {
            Ok(count) if count <= capacity => Ok(count),
            _ => Err(Error::Invalid),
        }
    }

    /// Collects return parameters as they are encoded.
    pub struct Writer<'a> {
        buf: &'a mut [u8],
        len: usize,
    }

    impl<'a> Writer<'a> {
        #[inline]
        pub fn new(buf: &'a mut [u8]) -> Self {
            Self { buf, len: 0 }
        }

        #[inline]
        pub fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
            let end = self.len.checked_add(bytes.len()).ok_or(Error::Invalid)?;
            self.buf
                .get_mut(self.len..end)
                .ok_or(Error::Invalid)?
                .copy_from_slice(bytes);
            self.len = end;
            Ok(())
        }

        /// Decode what was written as `R`.
        #[inline]
        pub fn finish<R: for<'de> FromHciBytes<'de>>(self) -> Result<R, Error> {
            R::from_hci_bytes_complete(&self.buf[..self.len]).map_err(|_| Error::Invalid)
        }
    }
}

/// bt-hci's extended scan and connect commands, which write one parameter
/// set per PHY selected where the catalog's layout always has two or three.
/// The stack functions read one set per PHY selected, in order.
///
/// The extended create connection commands exist wherever extended scanning
/// does, version 2 in fewer releases.
#[stm32wb_hci_macros::direct_available(hci_le_set_extended_scan_parameters)]
mod per_phy {
    use bt_hci::cmd::Cmd;
    use bt_hci::cmd::le::{LeExtCreateConn, LeSetExtScanParams};
    use stm32wb_hci_macros::{direct_available, direct_extern, direct_implemented};

    use super::__private as d;
    use super::{Direct, Error};

    direct_implemented!(hci_le_set_extended_scan_parameters);
    direct_implemented!(hci_le_extended_create_connection);
    direct_implemented!(hci_le_extended_create_connection_v2);

    /// The LE 1M and LE Coded PHYs, which scanning may select.
    const SCANNING_PHYS: u8 = 0b101;
    /// The LE 1M, LE 2M, and LE Coded PHYs, which initiating may select.
    const INITIATING_PHYS: u8 = 0b111;
    const SCAN_SET_WIDTH: usize = 5;
    const INITIATING_SET_WIDTH: usize = 16;

    /// The parameter sets for `phys`, if it selects only PHYs in `allowed`.
    fn sets<'a>(
        r: &mut d::Reader<'a>,
        phys: u8,
        allowed: u8,
        width: usize,
    ) -> Result<&'a [u8], Error> {
        if phys & !allowed != 0 {
            return Err(Error::Invalid);
        }
        r.take(phys.count_ones() as usize * width)
    }

    #[direct_available(hci_le_set_extended_scan_parameters)]
    impl Direct for LeSetExtScanParams {
        type Output = ();

        unsafe fn call(&self) -> Result<(), Error> {
            direct_extern!(hci_le_set_extended_scan_parameters);
            let mut buf = [0u8; 3 + 3 * SCAN_SET_WIDTH];
            let mut r = d::Reader::new(&mut buf, self.params())?;
            let &[own_address_type, scanning_filter_policy, scanning_phys] = r.array::<3>()?;
            let sets = sets(&mut r, scanning_phys, SCANNING_PHYS, SCAN_SET_WIDTH)?;
            r.finish()?;
            d::status(unsafe {
                hci_le_set_extended_scan_parameters(
                    own_address_type,
                    scanning_filter_policy,
                    scanning_phys,
                    sets.as_ptr(),
                )
            })
        }
    }

    #[direct_available(hci_le_extended_create_connection)]
    impl Direct for LeExtCreateConn {
        type Output = ();

        unsafe fn call(&self) -> Result<(), Error> {
            direct_extern!(hci_le_extended_create_connection);
            let mut buf = [0u8; 10 + 3 * INITIATING_SET_WIDTH];
            let mut r = d::Reader::new(&mut buf, self.params())?;
            let &[initiator_filter_policy, own_address_type, peer_address_type] = r.array::<3>()?;
            let peer_address = r.take(6)?;
            let &[initiating_phys] = r.array::<1>()?;
            let sets = sets(
                &mut r,
                initiating_phys,
                INITIATING_PHYS,
                INITIATING_SET_WIDTH,
            )?;
            r.finish()?;
            d::status(unsafe {
                hci_le_extended_create_connection(
                    initiator_filter_policy,
                    own_address_type,
                    peer_address_type,
                    peer_address.as_ptr(),
                    initiating_phys,
                    sets.as_ptr(),
                )
            })
        }
    }

    #[direct_available(hci_le_extended_create_connection_v2)]
    impl Direct for bt_hci::cmd::le::LeExtCreateConnV2 {
        type Output = ();

        unsafe fn call(&self) -> Result<(), Error> {
            direct_extern!(hci_le_extended_create_connection_v2);
            let mut buf = [0u8; 12 + 3 * INITIATING_SET_WIDTH];
            let mut r = d::Reader::new(&mut buf, self.params())?;
            let &[
                advertising_handle,
                subevent,
                initiator_filter_policy,
                own_address_type,
                peer_address_type,
            ] = r.array::<5>()?;
            let peer_address = r.take(6)?;
            let &[initiating_phys] = r.array::<1>()?;
            let sets = sets(
                &mut r,
                initiating_phys,
                INITIATING_PHYS,
                INITIATING_SET_WIDTH,
            )?;
            r.finish()?;
            d::status(unsafe {
                hci_le_extended_create_connection_v2(
                    advertising_handle,
                    subevent,
                    initiator_filter_policy,
                    own_address_type,
                    peer_address_type,
                    peer_address.as_ptr(),
                    initiating_phys,
                    sets.as_ptr(),
                )
            })
        }
    }
}

/// bt-hci's `LeSetPeriodicAdvSubeventData`, whose `Subevent_Param` list holds
/// variable-length entries so the catalog leaves its parameter layout
/// unresolved.
#[stm32wb_hci_macros::direct_available(hci_le_set_periodic_advertising_subevent_data)]
mod pawr_subevent {
    use bt_hci::cmd::{Cmd, SyncCmd};
    use stm32wb_hci_macros::{direct_extern, direct_implemented};

    use super::__private as d;
    use super::{Direct, Error};

    direct_implemented!(hci_le_set_periodic_advertising_subevent_data);

    impl Direct for bt_hci::cmd::le::LeSetPeriodicAdvSubeventData<'_> {
        type Output = <Self as SyncCmd>::Return;

        unsafe fn call(&self) -> Result<Self::Output, Error> {
            direct_extern!(hci_le_set_periodic_advertising_subevent_data);
            let mut buf = [0u8; 255];
            let mut r = d::Reader::new(&mut buf, self.params())?;
            let &[advertising_handle, num_subevents] = r.array::<2>()?;
            let subevents_start = 2;
            for _ in 0..num_subevents {
                let &[_, _, _, data_len] = r.array::<4>()?;
                r.take(usize::from(data_len))?;
            }
            r.finish()?;
            let subevents = &buf[subevents_start..];
            d::status(unsafe {
                hci_le_set_periodic_advertising_subevent_data(
                    advertising_handle,
                    num_subevents,
                    subevents.as_ptr(),
                )
            })?;
            let mut wbuf = [0u8; 1];
            let mut w = d::Writer::new(&mut wbuf);
            w.put(&[advertising_handle])?;
            w.finish()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::__private::{Writer, encode_union};
    use super::Error;
    use crate::wire::Uuid;

    #[test]
    fn encode_union_zeroes_unused_tail_bytes() {
        let mut buf = [0xAAu8; 16];
        let ptr = encode_union(&Uuid::Uuid16(0x180D), &mut buf).unwrap();
        assert_eq!(ptr, buf.as_ptr());
        assert_eq!(buf, [0x0D, 0x18, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn writer_put_rejects_out_of_bounds_writes() {
        let mut buf = [0u8; 2];
        let mut w = Writer::new(&mut buf);
        assert_eq!(w.put(&[1, 2]), Ok(()));
        assert_eq!(w.put(&[3]), Err(Error::Invalid));
    }

    #[test]
    fn error_implements_display_and_core_error() {
        extern crate std;

        fn assert_error<E: core::error::Error>(error: &E) -> std::string::String {
            std::format!("{error}")
        }

        let hci = Error::from(bt_hci::param::Status::UNKNOWN_CMD.to_result().unwrap_err());
        assert_eq!(assert_error(&hci), "Unknown HCI Command");
        assert_eq!(
            assert_error(&Error::Invalid),
            "invalid direct-call parameter or return layout"
        );
    }
}
