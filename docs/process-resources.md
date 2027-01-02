# Process resources: find a leak with one query

`platform::process::resources` says what a process holds and whether it leaks.
It is part of the base crate and needs no feature.

- `snapshot(pid)` / `current()`: one reading.
- `ResourceSampler::start(policy, activity)`: a thread that records this process.
  `report()` then returns a verdict, with `to_text()` and `to_json()`.
- `ResourceWatch::observe(...)`: the same judgement for a service that has its
  own timer.

## What each host reports

| Value | Linux | macOS | Windows |
|---|---|---|---|
| Open handles, threads, resident and peak memory, CPU time, start time | yes | yes | yes |
| Handle limit | yes | own process | no: there is none |
| Handles by kind | yes | yes | no: asking can block forever |
| Sockets whose peer closed | own process | own process | no |
| Context switches | yes | yes | no |

A missing value is `Reading::Unsupported` or `Reading::Unavailable`, and the
string `"unsupported"` or `"unavailable"` in JSON. It is never zero.

## Verdicts

| Verdict | Meaning |
|---|---|
| `leaking` | Closed sockets, or connections without a request, stayed for the whole persistence time; or the handles that remain when work ends at least doubled, by 64 or more |
| `suspect` | A smaller rise of handles or threads, or sockets whose peer only stopped sending |
| `unknown` | Not watched for long enough, or the host hides too much. Not a pass |
| `ok` | None of these |

A raw count never decides. A busy process may hold thousands of handles; what
counts is what it still holds when its work is done. Memory is reported but not
judged, because caches grow on purpose.

`Activity` tells the sampler what only the process knows: how much work is in
progress, and which connections still wait for a first request. The second one
matters when both ends of a connection leak. Each process then holds the other
one's socket open, and the host sees nothing wrong.
