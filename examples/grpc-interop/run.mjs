// Offline interoperability check. No npm dependencies or generated Rust code.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { connect, constants } from 'node:http2';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

// Minimal fixture codec for the two fields in each message of agent.proto.
function varint(n) {
    const bytes = [];
    while (n >= 128) {
        bytes.push((n & 127) | 128);
        n >>>= 7;
    }
    return Buffer.from([...bytes, n]);
}

function field(tag, text) {
    const data = Buffer.from(text);
    return Buffer.concat([Buffer.from([tag]), varint(data.length), data]);
}

function request(agent, input) {
    const body = Buffer.concat([field(10, agent), field(18, input)]);
    const prefix = Buffer.alloc(5);
    prefix.writeUInt32BE(body.length, 1);
    return Buffer.concat([prefix, body]);
}

function response(wire) {
    assert.equal(wire[0], 0);
    assert.equal(wire.readUInt32BE(1), wire.length - 5);
    let pos = 5;
    function read() {
        let n = 0;
        for (let shift = 0; shift < 35; shift += 7) {
            const byte = wire.readUInt8(pos++);
            n += (byte & 127) * 2 ** shift;
            if (byte < 128) return n;
        }
        assert.fail('invalid uint32');
    }
    assert.equal(read(), 10);
    const length = read();
    assert.ok(length <= wire.length - pos);
    const output = JSON.parse(wire.toString('utf8', pos, pos + length));
    pos += length;
    assert.equal(read(), 16);
    const steps = read();
    assert.equal(pos, wire.length);
    return { output, steps };
}

async function verify(client, token) {
    function open(credential, timeout) {
        return client.request({
            ':method': 'POST', ':path': '/toma.v1.Agent/Run',
            'content-type': 'application/grpc+proto', te: 'trailers',
            'grpc-timeout': timeout, authorization: 'Bearer ' + credential,
        });
    }

    async function call(wire, credential = token, timeout = '3S') {
        const stream = open(credential, timeout);
        let headers, trailers;
        stream.on('response', value => { headers = value; });
        stream.on('trailers', value => { trailers = value; });
        stream.end(wire);
        const chunks = [];
        for await (const chunk of stream) chunks.push(chunk);
        assert.equal(headers[':status'], 200);
        assert.equal(headers['content-type'], 'application/grpc');
        const status = trailers['grpc-status'];
        const body = Buffer.concat(chunks);
        if (status !== '0') assert.equal(body.length, 0);
        return { status, body };
    }

    const good = request('desk', 'hi');
    assert.equal((await call(good, 'invalid')).status, '16');
    assert.equal((await call(request('hello', 'hi'))).status, '7');
    assert.equal((await call(good.subarray(0, 4))).status, '3');
    assert.equal((await call(Buffer.from([0, 0, 1, 0, 1]))).status, '8');
    assert.equal((await call(good, token, '0n')).status, '4');

    // A partial request holds the shared slot. Probe with invalid credentials
    // only, so checking for release cannot repeat a business operation.
    async function expectSlot(expected) {
        for (let i = 0; i < 80; i++) {
            const { status } = await call(good, 'invalid');
            if (status === expected) return;
            assert.ok(['8', '16'].includes(status));
            await sleep(10);
        }
        assert.fail('admission did not reach expected state');
    }
    const pending = open(token, '10S');
    pending.write(good.subarray(0, 4));
    await expectSlot('8');
    const closed = once(pending, 'close');
    pending.close(constants.NGHTTP2_CANCEL);
    await closed;
    await expectSlot('16');

    const input = '工单-7 ' + '行'.repeat(64);
    const result = await call(request('desk', input));
    assert.equal(result.status, '0');
    assert.deepEqual(response(result.body), { output: input, steps: 2 });
}

function build() {
    const result = spawnSync('cargo', ['build', '--locked', '-p', 'toma-grpc',
        '--example', 'grpc-interop', '--message-format=json'],
        { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 16 * 1024 * 1024 });
    assert.equal(result.status, 0, 'failed to build the local fixture');
    for (const line of result.stdout.trim().split('\n')) {
        const event = JSON.parse(line);
        if (event.executable && event.target.name === 'grpc-interop') return event.executable;
    }
    assert.fail('missing fixture executable');
}

async function main() {
    const token = randomBytes(32).toString('hex');
    const host = spawn(build(), [], { stdio: ['pipe', 'pipe', 'inherit'], timeout: 20000 });
    const exited = once(host, 'exit');
    const lines = createInterface({ input: host.stdout });
    let client;
    try {
        host.stdin.end(token);
        const { value } = await lines[Symbol.asyncIterator]().next();
        const port = Number(value);
        assert.ok(Number.isInteger(port) && port > 0 && port <= 65535);
        client = connect('http://127.0.0.1:' + port);
        await once(client, 'connect');
        await verify(client, token);
        client.close();
        const [code] = await exited;
        assert.equal(code, 0);
        console.log('grpc-node steps=2 denied=7 unauthenticated=16 malformed=3 limit=8 deadline=4 cancelled=true');
    } finally {
        lines.close();
        client?.destroy();
        if (host.exitCode === null && host.signalCode === null) host.kill();
    }
}

// Golden vectors are independent of the Rust build.
assert.equal(request('desk', 'hi').toString('hex'), '000000000a0a046465736b12026869');
assert.deepEqual(response(Buffer.from('00000000080a04226869221002', 'hex')), { output: 'hi', steps: 2 });
if (!process.argv.includes('--vectors-only')) await main();
