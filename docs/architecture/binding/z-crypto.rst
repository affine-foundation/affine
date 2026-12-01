CPACF and cryptography
======================

**Z-CRYPTO-1.** Use STFLE to establish instruction availability, then
query the specific CPACF function code before selecting it. When an
operation can migrate, use the function set supported by every CPU
eligible to run it. Follow the operand and parameter-block format for
the selected function and resume partial completion with the updated
registers and continuation state where the instruction defines them.
``[PoP]`` (Message-Security-Assist and the instruction descriptions).

Boot verification
-----------------

**Z-CRYPTO-2.** Prefer KDSA EdDSA-Verify-Ed25519 (function 32) for
the root image once the hardware verifier passes the same acceptance tests
as the software verifier. KDSA takes the full ELF message and a parameter
block containing the Ed25519 signature and public key in the instruction's
big-endian format. Use the strict software verifier when the function is
unavailable. Both paths MUST reject tampering, noncanonical encodings
rejected by the strict verifier, and the small-order keys and signature
points it rejects. A signature rejected by the selected verifier fails
boot. ``[PoP]`` (z17, KDSA-EdDSA-Verify and Figure 26-14) and BOOT-4.

Entropy
-------

**Z-CRYPTO-3.** When the boot profile trusts the platform random generator,
use PRNO-TRNG conditioned output (function 114) to initialize and reseed
the kernel random generator and seed any stack canaries initialized
directly at IPL. Use the conditioned-output operand. If PRNO-TRNG is
unavailable, obtain entropy from another source trusted by the boot
profile before initializing those consumers (BOOT-8).
``[PoP]`` (Message-Security-Assist Extensions 5 and 7,
PERFORM RANDOM NUMBER OPERATION).

Service cryptography
--------------------

**Z-CRYPTO-4.** Local capability authorization follows OBJ-1 through OBJ-7
and REV-1 through REV-11. A userspace service that exports a token across a
trust boundary may use KMAC HMAC-SHA-256 for authentication. A service
that also needs confidentiality may use KMA AES-GCM and must ensure
nonce uniqueness for each key. The issuing service owns token audience,
expiry, and replay policy. Redemption of a token that carries revocable
authority must check that authority's current revocation state. For
workloads that require a protected-key backend, select the relevant
protected-key function and provision keys in the intended wrapping-key
domain. Native HMAC is part of MSA extension 11. ``[PoP]``
(Message-Security-Assist Extensions 8 and 11, KMAC, KMA and PCKMO).

Hardware and software comparison
--------------------------------

Run ``cargo xtask test --root-authentication`` to exercise signed IPL and
rejection through the production image loader. The test generates an
ephemeral Ed25519 key using OpenSSL. The nucleus IPL tests exercise the
PRNO conditioned and KDSA query paths and compare KDSA with strict software
verification when function 32 is available.

Exercise a signed root image, the same image with one signed byte
changed, an unsigned image in a verified profile, and invalid key and
signature encodings. Compare the same cases on both verification
backends with the same trusted key and ELF bytes. Time verifier entry
through the authentication decision on IBM Z and record the processor
model, partition profile, function availability, image size and latency
distribution. If available and authorized, record CPU-MF cryptography
counter deltas. Measure PRNO separately at seed and reseed sizes. Use
Hercules for functional coverage of the functions it implements.
