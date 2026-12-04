// The pods stubbi/qed's Kubernetes executor makes (rendered by its test
// `render_pods_for_the_admission_policy` into $PODS), through the admission
// policy of deploy/apps/qed/verify.yaml with this repository's harness, and
// through Pod Security `restricted` as namespaces.yaml enforces it.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { test } from 'node:test';
import { parseAllDocuments } from 'yaml';
import { admit } from './admission.mjs';

const docs = parseAllDocuments(readFileSync(new URL('../deploy/apps/qed/verify.yaml', import.meta.url), 'utf8'))
	.map((d) => d.toJS())
	.filter(Boolean);
const policy = docs.find((o) => o.kind === 'ValidatingAdmissionPolicy');
const binding = docs.find((o) => o.kind === 'ValidatingAdmissionPolicyBinding');
const role = docs.find((o) => o.kind === 'Role');
const config = structuredClone(docs.find((o) => o.kind === 'ConfigMap'));
const dir = process.env.PODS;
const files = readdirSync(dir).filter((f) => f.endsWith('.json') && !f.endsWith('.job.json')).sort();
const pods = files.map((f) => JSON.parse(readFileSync(`${dir}/${f}`, 'utf8')));
const jobs = readdirSync(dir).filter((f) => f.endsWith('.job.json')).map((f) => JSON.parse(readFileSync(`${dir}/${f}`, 'utf8')));
// kustomize pins the ConfigMap's image by digest, and the worker reads the same value.
config.data.image = pods[0].spec.containers[0].image;
const params = { 'qed-verify/qed-verify-image': config };
const request = (object) => ({ namespace: 'qed-verify', operation: 'CREATE', resource: 'pods', object });

test('the rendered pods cover every step label', () => {
	assert.deepEqual([...new Set(pods.map((p) => p.metadata.labels['qed.so/step']))].sort(), ['build', 'collect', 'fetch', 'replay']);
});

test('every pod the executor makes is admitted', () => {
	for (const pod of pods) {
		const r = admit(policy, binding, request(pod), params);
		assert.equal(r.admitted, true, `${pod.metadata.name}: ${JSON.stringify(r.messages)}`);
	}
});

test('the same pods with one rule broken are refused', () => {
	const breaks = [
		(p) => { p.spec.runtimeClassName = 'runc'; },
		(p) => { p.spec.automountServiceAccountToken = true; },
		(p) => { p.spec.containers[0].env.push({ name: 'K', valueFrom: { secretKeyRef: { name: 's', key: 'k' } } }); },
		(p) => { p.spec.volumes.push({ name: 'h', hostPath: { path: '/' } }); },
		(p) => { p.spec.containers[0].image = 'ghcr.io/stubbi/qed-verify:latest'; },
		(p) => { p.metadata.labels['qed.so/step'] = 'other'; },
	];
	for (const pod of pods) {
		for (const [i, b] of breaks.entries()) {
			const p = structuredClone(pod);
			b(p);
			assert.equal(admit(policy, binding, request(p), params).admitted, false, `${pod.metadata.name}, break ${i}`);
		}
	}
});

// namespaces.yaml labels qed-verify pod-security.kubernetes.io/enforce: restricted.
test('every pod meets Pod Security restricted', () => {
	for (const pod of pods) {
		const s = pod.spec;
		const name = pod.metadata.name;
		assert.equal(s.securityContext.runAsNonRoot, true, name);
		assert.notEqual(s.securityContext.runAsUser, 0, name);
		assert.equal(s.securityContext.seccompProfile.type, 'RuntimeDefault', name);
		assert.ok(!s.hostNetwork && !s.hostPID && !s.hostIPC, name);
		for (const v of s.volumes) assert.ok(v.persistentVolumeClaim || v.emptyDir, `${name}: ${JSON.stringify(v)}`);
		for (const c of s.containers) {
			assert.equal(c.securityContext.allowPrivilegeEscalation, false, name);
			assert.deepEqual(c.securityContext.capabilities.drop, ['ALL'], name);
			assert.ok(!c.securityContext.capabilities.add, name);
			assert.ok(!c.securityContext.privileged, name);
			assert.ok(!c.ports?.some((p) => p.hostPort), name);
			assert.equal(c.resources.requests.memory, c.resources.limits.memory, `${name}: the quota counts limits.memory`);
		}
	}
});

test('the worker needs no verb its Role lacks', () => {
	const allows = (group, resource, verb) =>
		role.rules.some((r) => r.apiGroups.includes(group) && r.resources.includes(resource) && r.verbs.includes(verb));
	for (const verb of ['create', 'get', 'list', 'delete']) {
		assert.ok(allows('batch', 'jobs', verb), `jobs ${verb}`);
		assert.ok(allows('', 'persistentvolumeclaims', verb), `persistentvolumeclaims ${verb}`);
	}
	for (const verb of ['get', 'list']) assert.ok(allows('', 'pods', verb), `pods ${verb}`);
	assert.ok(allows('', 'pods/log', 'get'));
	assert.ok(allows('', 'events', 'list'));
	for (const j of jobs) {
		assert.equal(j.spec.backoffLimit, 0);
		assert.ok(j.spec.ttlSecondsAfterFinished > 0 && j.spec.activeDeadlineSeconds > 0);
	}
});
