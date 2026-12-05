const [candidate, current] = process.argv.slice(2);
const versionPattern = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;
const numeric = /^\d+$/;

function parseVersion(value) {
    const match = versionPattern.exec(value);
    if (!match) throw new Error(`无效的发布版本：${value}`);
    return { core: match.slice(1, 4).map(BigInt), prerelease: match[4]?.split('.') ?? [] };
}

function compare(left, right) {
    for (const [index, part] of left.core.entries()) {
        if (part !== right.core[index]) return part > right.core[index] ? 1 : -1;
    }
    if (left.prerelease.length === 0 || right.prerelease.length === 0) {
        return Number(right.prerelease.length > 0) - Number(left.prerelease.length > 0);
    }
    for (const [index, part] of left.prerelease.entries()) {
        const other = right.prerelease[index];
        if (other === undefined) return 1;
        if (part === other) continue;
        const leftNumeric = numeric.test(part);
        const rightNumeric = numeric.test(other);
        if (leftNumeric && rightNumeric) {
            const leftNumber = BigInt(part);
            const rightNumber = BigInt(other);
            if (leftNumber !== rightNumber) return leftNumber > rightNumber ? 1 : -1;
        } else if (leftNumeric !== rightNumeric) {
            return leftNumeric ? -1 : 1;
        } else {
            return part > other ? 1 : -1;
        }
    }
    return left.prerelease.length === right.prerelease.length ? 0 : -1;
}

const release = parseVersion(candidate);
console.log(current === '' ? 1 : compare(release, parseVersion(current)));
