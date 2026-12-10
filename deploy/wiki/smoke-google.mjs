import assert from 'node:assert/strict';

const base = 'http://127.0.0.1:18080/gotrue';
const callback = 'https://wiki.walkup.studio/gotrue/callback';
async function request(path, method = 'GET') {
  return fetch(base + path, { method, redirect: 'manual', signal: AbortSignal.timeout(10000) });
}

const settings = await (await request('/settings')).json();
assert.equal(settings.external.google, true);
assert.equal(settings.external.email, false);
assert.equal((await request('/signup', 'POST')).status, 404);
assert.equal((await request('/otp', 'POST')).status, 404);
assert.equal((await request('/token?grant_type=password', 'POST')).status, 403);
assert.equal((await request('/admin/users')).status, 404);
assert.equal((await request('/logout', 'POST')).status, 403);
assert.equal((await request('/logout?scope=global', 'POST')).status, 403);
const localSignOut = await request('/logout?scope=local', 'POST');
assert.ok([401, 403].includes(localSignOut.status));
assert.match(localSignOut.headers.get('content-type') || '', /application\/json/);
assert.equal((await request('/authorize?provider=github')).status, 403);
const result = await request('/authorize?provider=google&redirect_to=https%3A%2F%2Fwiki.walkup.studio%2Fauth%2Fcallback');
assert.ok([302, 303, 307].includes(result.status));
const redirect = new URL(result.headers.get('location'));
assert.equal(redirect.origin, 'https://accounts.google.com');
assert.equal(redirect.searchParams.get('redirect_uri'), callback);
assert.equal(redirect.searchParams.get('client_id'), process.env.WIKI_GOOGLE_CLIENT_ID);
console.log('Kit Google OAuth gateway and callback configuration passed using a disposable client.');
