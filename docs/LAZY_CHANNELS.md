# Lazy channels

> **Status: not scheduled.** If a node's bootstrap paths all fail at once there is nothing left
> to carry a wake, which is worse than the memory the lazy design saves. Running every channel
> stays the default until there is an out-of-band bootstrap.

> **Status: not scheduled.** If a node's bootstrap paths all fail at the same time, nothing can
> be woken — which is the failure the operator actually cares about. Until there is an
> out-of-band bootstrap, running every channel is the safer default. The design below is kept
> for when that changes.

Every channel today runs from boot to shutdown: five sidecars, roughly 136 MB RSS on an
idle node. This note records how to turn them on only when they are needed, and why a lazy
channel cannot be woken by a link that is itself asleep.

## The problem

A channel only carries packets when **both** ends run it. If node A stops its Tailscale
sidecar and later wants that path, node B must start its sidecar at the same moment, or
the handshake never completes. Nothing can be woken over a channel that is down, so some
path has to stay up permanently and carry the request.

```
A: tailscale stopped ─┐
                      ├─ nothing to negotiate over ──✗
B: tailscale stopped ─┘
```

## Rules

1. **A bootstrap set never sleeps.** `Direct` always runs, because it needs no third party
   and holds no credentials. A node with only one network path may name one more channel
   as bootstrap; that channel then also never sleeps.
2. **Everything else is lazy.** A lazy channel starts on a wake request and stops after an
   idle period with no traffic and no suspicion.
3. **A wake travels over a live link.** Any `Up` link can carry it, including Direct. If
   no link is up, no wake can be sent: that is a full outage, not a lazy-start problem.
4. **Both ends start on the same request.** The waker starts its own sidecar and sends the
   request; the peer starts its sidecar and replies with the address it was assigned.
5. **The router prefers what is already running.** An established link at 5 ms beats
   waking a channel that might come up at 3 ms.

## Wire addition

One control frame, versioned with the rest of the wire format:

```
WAKE      { drivers: [u8], nonce: u64 }      -- "start these, then tell me your address"
WAKE_ACK  { nonce: u64, driver: u8, addr: SocketAddr } -- one reply per started driver
```

`WAKE_ACK` needs no encryption beyond the session it travels in: it is a hint about an
address, and the channel it describes still has to authenticate with the peer's long-term
key before it carries anything.

## When to wake

Wake is a last resort, because starting a sidecar costs 0.1–3 s (Tailscale and NetBird
restore a session; ZeroTier waits for the controller). The decision belongs to the router,
not to a timer:

| Condition | Action |
|---|---|
| A peer has one or more `Up` links | Do nothing. Lazy channels stay asleep. |
| Every link to a peer is `Down`/`Suspect` for `wake_after` (default 5 s) | Send wake for the peer's preferred lazy drivers, over any link that is up. |
| Still nothing after `wake_timeout` (default 20 s) | Wake the next driver in preference order; record a routing event. |
| A channel carried no packets for `sleep_after` (default 10 min) and no peer is currently degraded | Stop it and release its memory. |

The two affected peers decide independently. Peer B waking Tailscale for A does not
require A to have asked; A will see the new link `Up` on the next probe and may use it.

## What the operator sees

- `braid status` marks a sleeping channel `asleep` instead of `down`, so it is obvious that
  the path is idle rather than broken.
- The web panel shows the same state, plus the memory each running sidecar holds.
- `braid events` records `WakeRequested`, `WakeSucceeded` and `Slept`, so a failover that
  took three seconds is explainable after the fact.

## Failure modes this does not fix

- **Both bootstrap paths down at both ends.** No wake can be delivered. The node reports
  `unreachable (no bootstrap path)` and retries; nothing else is possible without an
  out-of-band channel.
- **A channel whose controller needs manual action.** ZeroTier authorization, or an expired
  Tailscale key, looks identical to a slow wake. The expiry banner and the `WAKE_ACK`
  timeout together tell them apart.
- **First contact with a new peer.** A node that only ever had lazy channels configured
  cannot be reached until someone wakes it over bootstrap.

## Budget

Only `Direct` at rest, everything else on demand:

| State | RSS |
|---|---|
| Direct only | ~6 MB |
| Direct + one channel awake | ~40 MB |
| All five awake | ~136 MB |

The saving is real but conditional: a node that is actively used across all five channels
pays the full amount anyway. The gain is on the many nodes that sit idle most of the day.
