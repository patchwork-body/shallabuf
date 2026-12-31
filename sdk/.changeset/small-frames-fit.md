---
"@shallabuf/core": patch
---

`maxMessageBytes` is 16384 by default, down from 65536, to match the realtime service's message limit: a larger batch goes out as several WebSocket messages.
