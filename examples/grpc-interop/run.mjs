// Offline interoperability check. No npm dependencies or generated Rust code.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { connect, constants } from 'node:http2';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

const runPath = '/toma.v1.Agent/Run';
const mailboxPath = '/toma.v1.Mailbox/Request';

// Both requests use two UTF-8 fields, with distinct methods and reply types.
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

function mailboxReply(wire) {
    assert.equal(wire[0], 0);
    assert.equal(wire.readUInt32BE(1), wire.length - 5);
    let pos = 5;
    function read() {
        let result = 0n;
        for (let shift = 0n; shift < 64n; shift += 7n) {
            const byte = wire.readUInt8(pos++);
            if (shift === 63n) assert.ok(byte <= 1);
            result |= BigInt(byte & 127) << shift;
            if (byte < 128) return result;
        }
        assert.fail('invalid uint64');
    }
    assert.equal(read(), 8n);
    const requestId = read();
    assert.equal(read(), 16n);
    const replyId = read();
    assert.ok(requestId > 0n && replyId > requestId);
    let body = '';
    if (pos < wire.length) {
        assert.equal(read(), 26n);
        const length = read();
        assert.equal(length, BigInt(wire.length - pos));
        body = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(wire.subarray(pos));
    }
    return { requestId, replyId, body };
}

async function verify(client, token, signals) {
    function open(credential, timeout, path = runPath) {
        return client.request({
            ':method': 'POST', ':path': path,
            'content-type': 'application/grpc+proto', te: 'trailers',
            'grpc-timeout': timeout, authorization: 'Bearer ' + credential,
        });
    }

    async function call(wire, credential = token, timeout = '3S', path = runPath) {
        const stream = open(credential, timeout, path);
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

    const send = (alias, body, auth = token) => call(request(alias, body), auth, '3S', mailboxPath);
    assert.equal((await send('tickets', input, 'invalid')).status, '16');
    assert.equal((await send('support', input)).status, '7');
    assert.equal((await send('desk', input)).status, '7');
    const first = await send('tickets', input);
    assert.equal(first.status, '0');
    assert.deepEqual(mailboxReply(first.body), {
        requestId: 1n, replyId: 2n, body: 'received ' + input,
    });

    // Wait for delivery before resetting the stream. This tests cancellation
    // while waiting for a reply, independently of the partial-body case.
    const held = open(token, '10S', mailboxPath);
    held.end(request('tickets', 'hold-for-reset'));
    assert.equal((await signals.next()).value, 'mailbox-received');
    await expectSlot('8');
    const reset = once(held, 'close');
    held.close(constants.NGHTTP2_CANCEL);
    await reset;
    assert.equal((await signals.next()).value, 'mailbox-cancelled');
    await expectSlot('16');
    const resumed = await send('tickets', 'again');
    assert.equal(resumed.status, '0');
    const answer = mailboxReply(resumed.body);
    assert.ok(answer.requestId > 3n);
    assert.equal(answer.body, 'received again');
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
        const signals = lines[Symbol.asyncIterator]();
        const { value } = await signals.next();
        const port = Number(value);
        assert.ok(Number.isInteger(port) && port > 0 && port <= 65535);
        client = connect('http://127.0.0.1:' + port);
        await once(client, 'connect');
        await verify(client, token, signals);
        client.close();
        const [code] = await exited;
        assert.equal(code, 0);
        console.log('grpc-node steps=2 denied=7 unauthenticated=16 malformed=3 limit=8 deadline=4 cancelled=true');
        console.log('grpc-mailbox correlated=true private=true reset=true recovered=true');
    } finally {
        lines.close();
        client?.destroy();
        if (host.exitCode === null && host.signalCode === null) host.kill();
    }
}

// Golden vectors are independent of the Rust build.
assert.equal(request('desk', 'hi').toString('hex'), '000000000a0a046465736b12026869');
assert.deepEqual(response(Buffer.from('00000000080a04226869221002', 'hex')), { output: 'hi', steps: 2 });
assert.deepEqual(mailboxReply(Buffer.from('0000000008080110021a026869', 'hex')),
    { requestId: 1n, replyId: 2n, body: 'hi' });
assert.deepEqual(mailboxReply(Buffer.from('0000000012088180808080808010108280808080808010', 'hex')),
    { requestId: 9007199254740993n, replyId: 9007199254740994n, body: '' });
assert.throws(() => mailboxReply(Buffer.from('000000000408021001', 'hex')));
assert.throws(() => mailboxReply(Buffer.from('0000000007080110021a01ff', 'hex')));
assert.throws(() => mailboxReply(Buffer.from('0000000007080110021a0210', 'hex')));
if (!process.argv.includes('--vectors-only')) await main();
