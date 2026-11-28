// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#[macro_export]
macro_rules! to_ibm {
    ($t:ty, $bit:expr) => {{
        const fn inner(bit: u32) -> $t {
            assert!(bit < <$t>::BITS, "IBM bit index out of range");
            1 << ((<$t>::BITS - 1) - bit)
        }
        inner($bit)
    }};
}
