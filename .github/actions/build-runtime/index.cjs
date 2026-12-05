'use strict';
const fs = require('node:fs');
const token = process.env.ACTIONS_RUNTIME_TOKEN;
const url = process.env.ACTIONS_RESULTS_URL;
if (token && url) {
  // Values go in a line-based runner file and the token is also a workflow command.
  // Reject line breaks before writing either destination, without echoing the value.
  let secureUrl = false;
  try { secureUrl = new URL(url).protocol === 'https:'; } catch { /* fail without exposing the value */ }
  if (/[\r\n]/.test(token + url) || !secureUrl) {
    throw new Error('Invalid cache runtime credentials');
  }
  console.log(`::add-mask::${token.replaceAll('%', '%25')}`);
  fs.appendFileSync(process.env.GITHUB_ENV,
    `ACTIONS_RUNTIME_TOKEN=${token}\nACTIONS_RESULTS_URL=${url}\n`);
}
