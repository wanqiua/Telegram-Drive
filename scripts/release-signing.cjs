const fs = require('node:fs');

// Release verification also serves clients installed before in-app updates were retired.
// Keep their public signing key independent of the application's runtime plugins.
function releasePublicKey() {
  const { publicKey } = JSON.parse(fs.readFileSync('dependency-policy/desktop-release-signing.json', 'utf8'));
  if (typeof publicKey !== 'string' || !publicKey.trim()) throw new Error('Missing desktop release public signing key.');
  return publicKey;
}
module.exports = { releasePublicKey };
