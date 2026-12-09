// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CallError, Continuation, PendingCall, Scheduler, Thread, ThreadStorage};
use crate::{
    hal::zarch::cpu::{
        clock::TimingFacilities,
        user::{Event, PortOperation, ThreadOperation},
    },
    sync::KernelContext,
    sys::{device, objects::PublishedThread, syscall},
};
use affine_uf::{object::Handle, status::StatusCode};

impl PendingCall {
    pub(super) fn from_event(event: Event) -> Option<Self> {
        Some(match event {
            Event::ThreadControl { handle, operation } => Self::ThreadControl { handle, operation },
            Event::Port { handle, operation } => Self::Port { handle, operation },
            Event::FutexWait {
                handle,
                offset,
                expected,
            } => Self::FutexWait {
                handle,
                offset,
                expected,
            },
            Event::Device { handle, operation } => Self::Device { handle, operation },
            _ => return None,
        })
    }
}

impl<'a, 'ipl> Scheduler<'a, 'ipl> {
    /// The caller is detached and its embedded wait and control records are idle.
    pub(super) unsafe fn run_call(
        &mut self,
        context: &mut KernelContext<'_>,
        caller: *mut Thread<'a, 'ipl>,
        call: PendingCall,
        timing: &TimingFacilities,
    ) -> Event {
        let task = unsafe { &mut *caller };
        task.continuation = None;
        let result = match call {
            PendingCall::Object(call) => Self::run_object_call(context, task, call),
            PendingCall::ThreadControl { handle, operation } => unsafe {
                self.run_control(context, caller, handle, operation, timing)
            },
            PendingCall::Port { handle, operation } => unsafe {
                Self::run_port(context, caller, handle, operation, timing)
            },
            PendingCall::FutexWait {
                handle,
                offset,
                expected,
            } => unsafe { Self::run_futex_wait(context, caller, handle, offset, expected) },
            PendingCall::Device { handle, operation } => {
                self.run_device(context, task, handle, operation, timing)
            }
        };
        if matches!(result, Event::RetryContended | Event::SliceExpired) {
            unsafe { (*caller).continuation = Some(Continuation::Call(call)) };
        }
        result
    }

    fn run_object_call(
        context: &mut KernelContext<'_>,
        task: &mut Thread<'a, 'ipl>,
        call: syscall::Call,
    ) -> Event {
        let domain = task.domain.resources();
        let Some(mut access) = domain.objects.try_access() else {
            return Event::RetryContended;
        };
        // The callee can be stored inside ART's program-call state. The
        // memory-copy calls borrow that Space, and the window call uses ART.
        let thread = task.identity.as_ref().map(PublishedThread::from_ref);
        let reply = if call.selector == affine_uf::syscall::WINDOW_BIND {
            syscall::invoke_object_call(
                context,
                &mut access,
                domain.space.get(),
                Some(&mut task.art),
                thread,
                call,
            )
        } else {
            let space = Thread::primary_space(&domain.space, &task.art);
            syscall::invoke_object_call(context, &mut access, space, None, thread, call)
        };
        match reply {
            Ok(words) => task.registers.syscall_return(StatusCode::OK, words),
            Err(CallError::Rejected(status)) => task.registers.syscall_return(status, [0; 3]),
            Err(CallError::Contended) => return Event::RetryContended,
            Err(CallError::SliceExpired) => return Event::SliceExpired,
        }
        Event::Interrupted
    }

    /// The scheduler owns the detached caller and its reserved control page.
    unsafe fn run_control(
        &mut self,
        context: &mut KernelContext<'_>,
        caller: *mut Thread<'a, 'ipl>,
        handle: Handle,
        operation: ThreadOperation,
        timing: &TimingFacilities,
    ) -> Event {
        let thread = unsafe { &mut *caller };
        let Some(mut access) = thread.domain.resources().objects.try_access() else {
            return Event::RetryContended;
        };
        let result = self.control(context, &mut access, caller, handle, operation, timing);
        drop(access);
        match result {
            Ok(None) => Event::ThreadControl { handle, operation },
            Ok(Some(words)) => {
                thread.registers.syscall_return(StatusCode::OK, words);
                Event::Interrupted
            }
            Err(status) => {
                thread.registers.syscall_return(status, [0; 3]);
                Event::Interrupted
            }
        }
    }

    /// The scheduler owns the detached caller and its embedded idle wait.
    unsafe fn run_port(
        context: &mut KernelContext<'_>,
        caller: *mut Thread<'a, 'ipl>,
        handle: Handle,
        operation: PortOperation,
        timing: &TimingFacilities,
    ) -> Event {
        let wait = unsafe { ThreadStorage::wait_address(caller) };
        let thread = unsafe { &mut *caller };
        let result = match unsafe { thread.port(context, wait, handle, operation, timing) } {
            Ok(None) => return Event::Port { handle, operation },
            Ok(Some(delivery)) => Ok(delivery),
            Err(CallError::Rejected(status)) => Err(status),
            Err(CallError::Contended) => {
                return Event::RetryContended;
            }
            Err(CallError::SliceExpired) => return Event::SliceExpired,
        };
        thread.return_port(result);
        Event::Interrupted
    }

    /// The scheduler owns the detached caller and its embedded idle wait.
    unsafe fn run_futex_wait(
        context: &mut KernelContext<'_>,
        caller: *mut Thread<'a, 'ipl>,
        handle: Handle,
        offset: u64,
        expected: u64,
    ) -> Event {
        let wait = unsafe { ThreadStorage::futex_address(caller) };
        let thread = unsafe { &mut *caller };
        match unsafe { thread.futex_wait(context, wait, handle, offset, expected) } {
            Ok(()) => Event::FutexWait {
                handle,
                offset,
                expected,
            },
            Err(CallError::Rejected(status)) => {
                thread.registers.syscall_return(status, [0; 3]);
                Event::Interrupted
            }
            Err(CallError::Contended) => Event::RetryContended,
            Err(CallError::SliceExpired) => Event::SliceExpired,
        }
    }

    fn run_device(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: &mut Thread<'a, 'ipl>,
        handle: Handle,
        operation: device::Operation,
        timing: &TimingFacilities,
    ) -> Event {
        let domain = thread.domain.resources();
        let Some(objects) = domain.objects.try_access() else {
            return Event::RetryContended;
        };
        let request = device::Request {
            objects,
            space: Thread::primary_space(&domain.space, &thread.art),
            handle,
            operation,
        };
        let reply = self.devices.request(context, timing, request);
        match reply {
            Ok(words) => thread.registers.syscall_return(StatusCode::OK, words),
            Err(status) => thread.registers.syscall_return(status, [0; 3]),
        }
        Event::Interrupted
    }
}
