# The avio book

Two editions of one book, built with [mdBook](https://rust-lang.github.io/mdBook/):

- `ja/`: the Japanese edition, **the source**.
- `en/`: the English edition, translated from it.

A change goes into the Japanese edition first, and the English edition follows in the same pull
request, so the two never describe different behaviour. Where they disagree, the Japanese text is
right and the English is fixed to match.

Both editions have the same pages at the same paths, so the link in each page's header
(`lang-switch.js`) opens the same page in the other language.

## Building

```sh
mdbook build book/en -d book/site
mdbook build book/ja -d book/site/ja
```

The site has the English edition at its root and the Japanese one under `ja/`, as it is published.
