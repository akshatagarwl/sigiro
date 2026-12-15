---
"sigiro": patch
---

Large coding-agent session logs are read instead of skipped. A log over 8 MiB is read in pieces of whole lines and stitched back together, so its traces are the ones a whole read gives; before, a log of about 16 MB or more ran out of the reader's 1 GB and was skipped every sync. A pi record too large for a piece drops `message.details`, which pi's interface shows and sigiro never reads.
