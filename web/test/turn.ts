// For tests that wind the clock themselves: what is under way done, however
// busy the machine is, before the clock goes on. The cryptography runs on
// threads of its own, so a wait of so many turns, or milliseconds, is one that
// a slow machine outlasts: the clock then runs past what the code under test
// would have done in time.
//
// After each test too, once what it made is stopped: what that brings is done
// on its own clock then. A mock timer cleared only in the next test takes one
// of that test's with it.

/** The cryptography under way. */
let busy = 0;
{
  const subtle = Object.getPrototypeOf(crypto.subtle) as Record<string, (...args: unknown[]) => Promise<unknown>>;
  for (const name of ["digest", "sign", "verify", "encrypt", "decrypt", "deriveBits", "deriveKey", "importKey", "exportKey", "generateKey", "wrapKey", "unwrapKey"]) {
    const call = subtle[name]!;
    subtle[name] = function (...args) {
      busy++;
      return call.apply(this, args).finally(() => busy--);
    };
  }
}

/** What is under way done, as far as it needs no timer: with no time going by on the tests' clock (which leaves `setImmediate` alone). */
export async function turn(): Promise<void> {
  for (let idle = 0; idle < 3; idle = busy > 0 ? 0 : idle + 1) await new Promise((r) => setImmediate(r));
}
