---
name: tori
description: Search second-hand listings on tori.fi, the Finnish marketplace. Use it for prices or offers of used goods in Finland.
---

Run `via run tori/search "WORDS"` with Finnish words, such as `"lasten sänky"`. It prints
the newest listings, one per line: title, price, age, make, place, address. Set
`VIA_ON=TARGET` to use another browser than `web`.

To read a listing, run `via web open ADDRESS` and `via web text --main`.
A person can watch the same search with `via show tori WORDS`.
