# How arrival ranges work

`crates/core/src/predict.rs`. Every past trip on the same line and direction is
one example of how delay changes along the route. Examples are weighted by time
of day, kind of day, age, and how similar their delay was at the vehicle's
current stop; the range is the weighted 10th to 90th percentile. A prior centred
on the agency's own estimate keeps ranges honest while there is little history.
Unit tests check 80% coverage on simulated trips; it has not yet been measured
against real arrivals.
