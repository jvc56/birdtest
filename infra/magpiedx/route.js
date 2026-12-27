import cf from 'cloudfront';

const store = cf.kvs();

// Each deploy is a folder of its own in the bucket, named by its version
// (web-v0.1.0/index.html). The key-value store's `release` says which one the
// site is, so a deploy goes live, or is rolled back, all at once. The version
// is part of the cache key, so nothing needs invalidating.
async function handler(event) {
    const request = event.request;
    let release = '';
    try {
        release = await store.get('release');
    } catch (error) {
        // No `release` yet: nothing has been deployed.
    }
    if (!release) {
        return {
            statusCode: 503,
            headers: { 'cache-control': { value: 'no-store' } },
            body: 'MAGPIEdx is not published yet.'
        };
    }
    let uri = request.uri;
    if (uri === '/') {
        uri = '/index.html';
    } else if (uri === '/wasmentry' || uri.startsWith('/wasmentry/') || uri.startsWith('/releases/')) {
        // The first browser version's addresses, which its share links name,
        // for when magpie.birdtest.org moves here (MAGPIE's
        // gui/public/_redirects): the page there opens the link in MAGPIEdx.
        uri = '/old-link.html';
    }
    request.uri = '/' + release + uri;
    return request;
}
