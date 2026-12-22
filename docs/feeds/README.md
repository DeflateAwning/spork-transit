# Notes on each city's feeds

What is odd about each agency's data, and what the code or `spork.toml` does
about it. Checked in December 2026.

| City | Agency | API key | Polled | Live data |
|---|---|---|---|---|
| [Calgary](calgary.md) | Calgary Transit | no | adaptively | vehicles, trips, alerts |
| [Edmonton](edmonton.md) | ETS | no | adaptively | vehicles, trips, alerts |
| [Toronto](toronto.md) | TTC | no | adaptively | vehicles, trips, alerts; no subway |
| [Vancouver](vancouver.md) | TransLink | yes | every 270 s | vehicles, trips, alerts |
| [Montréal](montreal.md) | STM | yes | every 20 s | vehicles, trips; no metro |
| [Ottawa](ottawa.md) | OC Transpo | yes | every 30 s | vehicles, trips |

"Adaptively" is explained in [How the feeds are polled](../polling.md). Getting
API keys is covered in the [main README](../../README.md#api-keys).
