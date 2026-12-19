`nip46.js` holds what the website needs to talk to a remote signer (NIP-46) and to draw a QR code: parts of nostr-tools 2.26.1 (Unlicense), with the noble and scure libraries that it uses (MIT, Paul Miller), and uqr 0.1.3 (MIT, Anthony Fu). The page only loads it for someone who signs in with a remote signer.

To build it again, write this in `entry.js`:

```js
export { BunkerSigner, createNostrConnectURI, parseBunkerInput } from "nostr-tools/nip46";
export { SimplePool } from "nostr-tools/pool";
export { generateSecretKey, getPublicKey } from "nostr-tools/pure";
export { encode } from "uqr";
```

Then run:

```sh
npm install nostr-tools@2.26.1 uqr@0.1.3 esbuild
npx esbuild entry.js --bundle --minify --format=esm --legal-comments=none --outfile=nip46.js
```
