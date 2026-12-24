# Upstream

- Repository: https://github.com/RustAudio/cpal
- Version: 0.18.2 from crates.io, commit `e1612d5d98152f8dc2a62e1b51ef7cbf4f7f26b7`
- License: Apache-2.0, see `LICENSE`

Local changes in `src/host/pulseaudio/`, each marked "Local change":

- Playback streams set `no_move`. Without it PulseAudio moves a player to another sink when
  its own disappears, and the wrong room plays.
- The minimum request is a quarter of the buffer instead of half. With half, PulseAudio sets
  the sink latency to zero and used 36 to 49 % CPU for four players instead of about 4 %.
- The first callback reports the requested buffer as latency instead of zero. With zero, the
  first 3.8 s of every stream played 150 ms off and then jumped.
- Dropping a playback stream whose sink is gone no longer waits forever. PulseAudio answers
  the delete with an error, and the driver thread never learned that it is over.

Drop this copy when cpal covers all four.
