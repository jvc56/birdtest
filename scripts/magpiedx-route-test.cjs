const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const vm = require('node:vm');
const source = readFileSync('infra/magpiedx/route.js', 'utf8')
    .replace("import cf from 'cloudfront';", '');
function route(release, uri) {
    const get = async () => {
        if (release === null) throw new Error('no such key');
        return release;
    };
    return vm.runInNewContext(source + '\nhandler(event)', {
        cf: { kvs: () => ({ get }) },
        event: { request: { uri } }
    });
}
(async () => {
    assert.equal((await route(null, '/')).statusCode, 503);
    const cases = {
        '/': '/index.html',
        '/index.html': '/index.html',
        '/engine/magpie_gui_worker.wasm': '/engine/magpie_gui_worker.wasm',
        '/data/lexica/CSW24.kwg': '/data/lexica/CSW24.kwg',
        '/missing.js': '/missing.js',
        '/wasmentry': '/old-link.html',
        '/wasmentry/': '/old-link.html',
        '/releases/wasm-preview-v0.1.3/wasmentry/': '/old-link.html',
        // Another deploy's folder can't be reached through the site.
        '/web-v0.0.9/index.html': '/web-v0.0.9/index.html'
    };
    for (const [uri, file] of Object.entries(cases)) {
        assert.equal((await route('web-v0.1.0', uri)).uri, '/web-v0.1.0' + file);
    }
    console.log('MAGPIEdx routing passed');
})();
