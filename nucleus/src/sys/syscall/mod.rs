// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    device, machine,
    objects::{ObjectAccess, ObjectSpace, ThreadTarget},
};
use crate::{
    hal::zarch::cpu::art::ArtContext,
    hal::zarch::cpu::clock::{ClockError, MONOTONIC_CLOCK, TimingFacilities},
    hal::zarch::cpu::{
        ctlreg::Cr1,
        inventory::CPUS,
        user::{Event, PortOperation, ThreadOperation},
    },
    mm::dat::{AddressSpace, DatError, UNMAP_BATCH_STEPS},
    sync::KernelContext,
};
use affine_uf::{
    address::{VirtAddr, VirtRange},
    fault::Actions,
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        BUDGET_CONFIG, CAP_DROP, CAP_DUP, CAP_MINT, CAP_MOVE, CAP_REVOKE, CPU_SUMMARY,
        CPU_TOPOLOGY, CSPACE_GROW, DEVICE_BIND, DEVICE_CSS_INFO, DEVICE_DERIVE_EXTENT,
        DEVICE_EVENTS, DEVICE_FENCE, DEVICE_LISTEN, DEVICE_MAP_DMA, DEVICE_QUERY, DEVICE_RESET, DEVICE_SUBMIT,
        DEVICE_SUBMIT_TIMED,
        DEVICE_UNMAP_DMA, FAULT_INFO, FAULT_MAP_RETRY, FAULT_REPLY, FUTEX_WAIT, FUTEX_WAKE, MACHINE_INFO,
        MACHINE_INFO_RESTART_LIMITS, MACHINE_INFO_RETIREMENT_LIMITS, MACHINE_INFO_WINDOW_LIMITS,
        OBJ_CLOSE, OBJ_CREATE, OBJ_INFO,
        POOL_MERGE, POOL_SPLIT, POOL_USAGE, PORT_CALL, PORT_CALL_INFO, PORT_CALL_RECORD, PORT_RECV,
        PORT_RECV_RECORD, PORT_REPLY, PORT_REPLY_RECV, PORT_SEND, REGION_INFO, REGION_LOAD,
        REGION_MERGE, REGION_SPLIT, REGION_ZERO, REPLY_DETACH, REPLY_SEND, SIGNAL_ARM, SIGNAL_BIND,
        SIGNAL_CLEAR, SIGNAL_RAISE, SIGNAL_SOURCE, SIGNAL_WAIT, SPACE_MAP, SPACE_PROTECT,
        SPACE_QUERY, SPACE_REPLACE, SPACE_UNMAP, THREAD_CANCEL_WAIT, THREAD_CONFIG, THREAD_EXIT,
        THREAD_EXIT_INFO, THREAD_FAULT_STATUS, THREAD_KILL, THREAD_REGS, THREAD_RESUME,
        TASK_CLOSE, TASK_CREATE, TASK_INFO, THREAD_CONFIG_TASK, THREAD_SET_FAULT, THREAD_SET_PRIORITY, THREAD_START, THREAD_STOP, THREAD_WAIT_INFO,
        THREAD_YIELD, TIME_NOW, TRANSFER_CANCEL, TRANSFER_QUERY, WINDOW_BIND, WINDOW_INFO,
        WINDOW_UNBIND,
    },
    thread::InitialRegisters,
};
use affine_messages::{Diagnostic, Record, ids};
mod handlers;
mod window;

use handlers::*;

use core::{
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

#[derive(Clone, Copy)]
pub struct Call {
    pub selector: u64,
    pub handle: Handle,
    pub args: [u64; 4],
}

type Reply = Result<[u64; 3], StatusCode>;
type ObjectCall = fn(&mut ObjectAccess<'_, '_, '_>, &mut KernelContext<'_>, Call) -> Reply;
type UserMemoryCall =
    fn(&mut ObjectAccess<'_, '_, '_>, &AddressSpace<'_, '_>, &mut KernelContext<'_>, Call) -> Reply;

/// The caller is the executing CPU's synchronous SVC handler. It must
/// finish before restoring the suspended user continuation.
pub unsafe fn dispatch(
    context: &mut KernelContext<'_>,
    call: Call,
    scheduled: bool,
) -> (Reply, Event) {
    if scheduled {
        match thread_operation(call) {
            Ok(Some(operation)) => {
                return (
                    Ok([0; 3]),
                    Event::ThreadControl {
                        handle: call.handle,
                        operation,
                    },
                );
            }
            Err(status) => return (Err(status), Event::Interrupted),
            Ok(None) => {}
        }
    }
    if scheduled
        && matches!(
            call.selector,
            PORT_CALL
                | PORT_CALL_RECORD
                | PORT_RECV
                | PORT_RECV_RECORD
                | PORT_SEND
                | SIGNAL_WAIT
                | PORT_REPLY
                | PORT_REPLY_RECV
                | PORT_CALL_INFO
                | REPLY_DETACH
                | FAULT_INFO
                | FAULT_MAP_RETRY
                | FAULT_REPLY
        )
    {
        let [a, b, c, reserved] = call.args;
        let operation = match call.selector {
            PORT_CALL => PortOperation::Call {
                words: [a, b, c],
                deadline: reserved,
            },
            PORT_CALL_RECORD if reserved == 0 => PortOperation::CallRecord {
                address: a,
                length: b,
                deadline: c,
            },
            PORT_RECV_RECORD => PortOperation::ReceiveRecord {
                address: a,
                capacity: b,
                slots: c,
                deadline: reserved,
            },
            PORT_SEND if c == 0 => PortOperation::Send {
                words: [a, b],
                deadline: reserved,
            },
            SIGNAL_WAIT if [b, c, reserved] == [0; 3] => PortOperation::SignalWait { deadline: a },
            PORT_RECV if [a, b, c] == [0; 3] => PortOperation::Receive { deadline: reserved },
            PORT_REPLY if reserved == 0 => PortOperation::Reply([a, b, c]),
            PORT_REPLY_RECV => PortOperation::ReplyReceive {
                words: [a, b, c],
                port: Handle::from_raw(reserved),
            },
            PORT_CALL_INFO if call.args == [0; 4] => PortOperation::CallInfo,
            REPLY_DETACH if [b, c, reserved] == [0; 3] => {
                let Ok(slot) = u32::try_from(a) else {
                    return (Err(StatusCode::INVALID_ARGUMENT), Event::Interrupted);
                };
                PortOperation::DetachReply(slot)
            }
            FAULT_INFO if call.args == [0; 4] => PortOperation::FaultInfo,
            FAULT_MAP_RETRY => {
                let rights = match decode_rights(reserved) {
                    Ok(rights) => rights,
                    Err(status) => return (Err(status), Event::Interrupted),
                };
                PortOperation::FaultMapRetry {
                    space: Handle::from_raw(a),
                    region: Handle::from_raw(b),
                    offset: c,
                    rights,
                }
            }
            FAULT_REPLY => PortOperation::FaultReply {
                action: a,
                edits: [b, c, reserved],
            },
            _ => return (Err(StatusCode::INVALID_ARGUMENT), Event::Interrupted),
        };
        return (
            Ok([0; 3]),
            Event::Port {
                handle: call.handle,
                operation,
            },
        );
    }
    if scheduled && let Some(operation) = device_operation(call) {
        return match operation {
            Ok(operation) => (
                Ok([0; 3]),
                Event::Device {
                    handle: call.handle,
                    operation,
                },
            ),
            Err(status) => (Err(status), Event::Interrupted),
        };
    }
    if scheduled && call.selector == FUTEX_WAIT {
        let [offset, expected, 0, 0] = call.args else {
            return (Err(StatusCode::INVALID_ARGUMENT), Event::Interrupted);
        };
        return (
            Ok([0; 3]),
            Event::FutexWait {
                handle: call.handle,
                offset,
                expected,
            },
        );
    }
    if scheduled && call.selector == SPACE_UNMAP {
        return match scheduled_unmap(call) {
            Ok(event) => (Ok([0; 3]), event),
            Err(status) => (Err(status), Event::Interrupted),
        };
    }
    if scheduled && matches!(call.selector, CAP_REVOKE | CAP_DROP | OBJ_CLOSE) {
        if call.args != [0; 4] {
            return (Err(StatusCode::INVALID_ARGUMENT), Event::Interrupted);
        }
        let event = Event::Capability {
            handle: call.handle,
            close: call.selector != CAP_REVOKE,
        };
        return (Ok([0; 3]), event);
    }
    if scheduled && matches!(call.selector, THREAD_EXIT | THREAD_YIELD) {
        let [value, reserved @ ..] = call.args;
        if call.handle.raw() != 0
            || reserved != [0; 3]
            || (call.selector == THREAD_YIELD && value != 0)
        {
            return (Err(StatusCode::INVALID_ARGUMENT), Event::Interrupted);
        }
        let event = if call.selector == THREAD_YIELD {
            Event::Yield
        } else {
            Event::Exit(value)
        };
        return (Ok([0; 3]), event);
    }
    (unsafe { dispatch_call(context, call) }, Event::Interrupted)
}

fn thread_operation(call: Call) -> Result<Option<ThreadOperation>, StatusCode> {
    let operation = match (call.selector, call.args) {
        (THREAD_START, [0, 0, 0, 0]) => ThreadOperation::Start,
        (THREAD_STOP, [0, 0, 0, 0]) => ThreadOperation::Stop,
        (THREAD_RESUME, [0, 0, 0, 0]) => ThreadOperation::Resume,
        (THREAD_KILL, [0, 0, 0, 0]) => ThreadOperation::Kill,
        (THREAD_CANCEL_WAIT, [generation, 0, 0, 0]) if generation != 0 => {
            ThreadOperation::CancelWait(generation)
        }
        (THREAD_WAIT_INFO, [0, 0, 0, 0]) => ThreadOperation::ReadWait,
        (THREAD_REGS, [0, 0, 0, 0]) => ThreadOperation::ReadRegisters,
        (THREAD_SET_PRIORITY, [priority, 0, 0, 0]) => ThreadOperation::SetPriority(
            u8::try_from(priority).map_err(|_| StatusCode::INVALID_ARGUMENT)?,
        ),
        (
            THREAD_START | THREAD_STOP | THREAD_RESUME | THREAD_KILL | THREAD_REGS
            | THREAD_SET_PRIORITY | THREAD_CANCEL_WAIT | THREAD_WAIT_INFO,
            _,
        ) => {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        _ => return Ok(None),
    };
    Ok(Some(operation))
}

unsafe fn dispatch_call(context: &mut KernelContext<'_>, call: Call) -> Reply {
    if matches!(call.selector, WINDOW_BIND | WINDOW_UNBIND | WINDOW_INFO) {
        let (objects, _, Some(art), Some(thread)) = unsafe { active_domain(context) }? else {
            return Err(StatusCode::UNSUPPORTED);
        };
        let mut access = objects.access();
        return match call.selector {
            WINDOW_BIND => window::bind(&mut access, art, thread, context, call),
            WINDOW_UNBIND => window::unbind(art, context, call),
            WINDOW_INFO => window::info(art, call),
            _ => unreachable!(),
        };
    }
    let copied: Option<UserMemoryCall> = match call.selector {
        REGION_LOAD => Some(region_load),
        THREAD_CONFIG | THREAD_CONFIG_TASK => Some(thread_config),
        _ => None,
    };
    if let Some(handler) = copied {
        let (objects, space, _, _) = unsafe { active_domain(context) }?;
        return handler(&mut objects.access(), space, context, call);
    }
    let handler: ObjectCall = match call.selector {
        CPU_SUMMARY if call.handle.raw() == 0 && call.args == [0; 4] => {
            return Ok(CPUS.summary().words());
        }
        CPU_TOPOLOGY if call.handle.raw() == 0 => {
            let [index, 0, 0, 0] = call.args else {
                return Err(StatusCode::INVALID_ARGUMENT);
            };
            let index = u16::try_from(index).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
            return CPUS
                .topology(index)
                .map(|cpu| cpu.words())
                .ok_or(StatusCode::INVALID_ARGUMENT);
        }
        CPU_SUMMARY | CPU_TOPOLOGY => return Err(StatusCode::INVALID_ARGUMENT),
        MACHINE_INFO if call.handle.raw() == 0 => {
            return match call.args {
                [0, 0, 0, 0] => Ok(machine::info().words()),
                [MACHINE_INFO_RESTART_LIMITS, 0, 0, 0] => {
                    Ok([UNMAP_BATCH_STEPS, crate::mm::lineage::REVOCATION_BATCH, 0])
                }
                [MACHINE_INFO_WINDOW_LIMITS, 0, 0, 0] => {
                    Ok([crate::hal::zarch::cpu::art::MAX_WINDOWS as u64, 0, 0])
                }
                [MACHINE_INFO_RETIREMENT_LIMITS, 0, 0, 0] => {
                    Ok([crate::sys::scheduler::RETIREMENT_BATCH, 0, 0])
                }
                _ => Err(StatusCode::INVALID_ARGUMENT),
            };
        }
        TIME_NOW if call.handle.raw() == 0 && call.args == [0; 4] => {
            return time_now(context).map(|now| [now, 0, 0]);
        }
        MACHINE_INFO | TIME_NOW => return Err(StatusCode::INVALID_ARGUMENT),
        OBJ_CREATE => object_create,
        OBJ_INFO => object_info,
        TASK_CREATE => task_create,
        TASK_CLOSE => task_close,
        TASK_INFO => task_info,
        DEVICE_QUERY => device_query,
        DEVICE_CSS_INFO => css_device_info,
        DEVICE_DERIVE_EXTENT => device_derive_extent,
        CAP_MOVE => cap_move,
        CAP_DUP | CAP_MINT => cap_derive,
        CSPACE_GROW => cspace_grow,
        BUDGET_CONFIG => budget_config,
        POOL_SPLIT => pool_split,
        POOL_MERGE => pool_merge,
        POOL_USAGE => pool_usage,
        REGION_INFO => region_info,
        REGION_MERGE => region_merge,
        REGION_SPLIT => region_split,
        REGION_ZERO => region_zero,
        SIGNAL_RAISE => signal_raise,
        FUTEX_WAKE => futex_wake,
        REPLY_SEND => send_reply,
        SIGNAL_CLEAR => signal_clear,
        THREAD_SET_FAULT => thread_set_fault,
        THREAD_FAULT_STATUS => thread_fault_status,
        THREAD_EXIT_INFO => thread_exit_info,
        SIGNAL_BIND => signal_bind,
        SIGNAL_SOURCE => signal_source,
        SIGNAL_ARM => signal_arm,
        SPACE_MAP => space_map,
        SPACE_UNMAP => space_unmap,
        SPACE_PROTECT => space_protect,
        SPACE_QUERY => space_query,
        SPACE_REPLACE => space_replace,
        OBJ_CLOSE | CAP_DROP => close,
        _ => return Err(StatusCode::UNSUPPORTED),
    };
    let (objects, _, _, _) = unsafe { active_domain(context) }?;
    handler(&mut objects.access(), context, call)
}

fn device_operation(call: Call) -> Option<Result<device::Operation, StatusCode>> {
    use device::Operation;
    let operation = match (call.selector, call.args) {
        (DEVICE_BIND, [port, badge, 0, 0]) => Operation::Bind {
            port: Handle::from_raw(port),
            badge,
        },
        (DEVICE_SUBMIT, [operation, address, length, 0]) => Operation::Submit {
            operation,
            address,
            length,
            timeout_ns: 500_000_000,
        },
        (DEVICE_SUBMIT_TIMED, [operation, address, length, timeout_ns]) => Operation::Submit {
            operation,
            address,
            length,
            timeout_ns,
        },
        (DEVICE_MAP_DMA, [region, offset, length, direction]) => Operation::MapDma {
            region: Handle::from_raw(region),
            offset,
            length,
            direction,
        },
        (DEVICE_UNMAP_DMA, [binding, 0, 0, 0]) => Operation::UnmapDma(binding),
        (TRANSFER_QUERY, [ticket, address, capacity, 0]) => Operation::Result {
            ticket,
            address,
            capacity,
        },
        (TRANSFER_CANCEL, [ticket, 0, 0, 0]) => Operation::Cancel(ticket),
        (DEVICE_FENCE, [0, 0, 0, 0]) => Operation::Fence,
        (DEVICE_RESET, [0, 0, 0, 0]) => Operation::Reset,
        (DEVICE_LISTEN, [0, 0, 0, 0]) => Operation::Listen,
        (DEVICE_EVENTS, [0, 0, 0, 0]) => Operation::Events,
        (
            DEVICE_BIND | DEVICE_SUBMIT | TRANSFER_QUERY | TRANSFER_CANCEL | DEVICE_FENCE
            | DEVICE_RESET | DEVICE_UNMAP_DMA | DEVICE_LISTEN | DEVICE_EVENTS,
            _,
        ) => return Some(Err(StatusCode::INVALID_ARGUMENT)),
        _ => return None,
    };
    Some(Ok(operation))
}

/// Only the synchronous SVC handler on this CPU can borrow the published
/// domain. The borrows end before resuming its suspended continuation.
unsafe fn active_domain<'a, 'ipl>(
    context: &KernelContext<'_>,
) -> Result<
    (
        &'a ObjectSpace<'a, 'ipl>,
        &'a AddressSpace<'a, 'ipl>,
        Option<&'a mut ArtContext<'a, 'ipl>>,
        Option<crate::sys::objects::PublishedThread>,
    ),
    StatusCode,
> {
    let active = context.cpu().active_domain.0.load(Ordering::Acquire);
    let domain =
        unsafe { active.cast::<Domain<'a, 'ipl>>().as_ref() }.ok_or(StatusCode::INVALID_HANDLE)?;
    let mut space = unsafe { &*domain.space };
    if let Some(alternate) = domain.alternate {
        let alternate = unsafe { &*alternate };
        let asce = unsafe { Cr1::read() }.0;
        if asce == alternate.asce() {
            space = alternate;
        } else if asce != space.asce() {
            return Err(StatusCode::INVALID_ADDRESS);
        }
    }
    Ok(unsafe {
        (
            &*domain.objects,
            space,
            domain.art.map(|art| &mut *art),
            domain.thread,
        )
    })
}

#[derive(Debug)]
pub enum UserDispatchError {
    AddressSpace(DatError),
    Busy,
}

impl Diagnostic for UserDispatchError {
    fn record(&self) -> Record {
        match self {
            Self::AddressSpace(error) => error.record(),
            Self::Busy => ids::AFNSYSC001E,
        }
    }
}

/// Bind the running Thread's Space and CSpace together. Transitions run
/// with asynchronous interrupts masked, and the pair stays borrowed until
/// the supervisor continuation clears the binding and restores CR1.
pub fn with_user_objects<'a, 'ipl, R>(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'a, 'ipl>,
    objects: *const ObjectSpace<'a, 'ipl>,
    user: impl FnOnce() -> R,
) -> Result<R, UserDispatchError> {
    with_user_domain(context, space, None, objects, None, None, user)
}

pub fn with_user_art<'a, 'ipl, R>(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'a, 'ipl>,
    alternate: Option<&AddressSpace<'a, 'ipl>>,
    objects: *const ObjectSpace<'a, 'ipl>,
    art: *mut ArtContext<'a, 'ipl>,
    thread: Option<crate::sys::objects::PublishedThread>,
    user: impl FnOnce() -> R,
) -> Result<R, UserDispatchError> {
    with_user_domain(context, space, alternate, objects, Some(art), thread, user)
}

fn with_user_domain<'a, 'ipl, R>(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'a, 'ipl>,
    alternate: Option<&AddressSpace<'a, 'ipl>>,
    objects: *const ObjectSpace<'a, 'ipl>,
    art: Option<*mut ArtContext<'a, 'ipl>>,
    thread: Option<crate::sys::objects::PublishedThread>,
    user: impl FnOnce() -> R,
) -> Result<R, UserDispatchError> {
    let active = &context.cpu().active_domain;
    let domain = Domain {
        objects,
        space,
        alternate: alternate.map(ptr::from_ref),
        art,
        thread,
    };
    space
        .with_dispatch_primary(context, alternate, || {
            let _binding = active.bind(&domain)?;
            Ok(user())
        })
        .map_err(UserDispatchError::AddressSpace)?
}

struct Domain<'a, 'ipl> {
    objects: *const ObjectSpace<'a, 'ipl>,
    space: *const AddressSpace<'a, 'ipl>,
    alternate: Option<*const AddressSpace<'a, 'ipl>>,
    art: Option<*mut ArtContext<'a, 'ipl>>,
    thread: Option<crate::sys::objects::PublishedThread>,
}

pub struct ActiveDomain(AtomicPtr<()>);

impl ActiveDomain {
    pub const fn new() -> Self {
        Self(AtomicPtr::new(ptr::null_mut()))
    }

    fn bind<'a>(&'a self, domain: &'a Domain<'_, '_>) -> Result<Binding<'a>, UserDispatchError> {
        self.0
            .compare_exchange(
                ptr::null_mut(),
                ptr::from_ref(domain).cast_mut().cast(),
                Ordering::Release,
                Ordering::Relaxed,
            )
            .map_err(|_| UserDispatchError::Busy)?;
        Ok(Binding(&self.0))
    }
}

struct Binding<'a>(&'a AtomicPtr<()>);

impl Drop for Binding<'_> {
    fn drop(&mut self) {
        self.0.store(ptr::null_mut(), Ordering::Release);
    }
}
