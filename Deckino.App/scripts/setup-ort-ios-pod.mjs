// Workaround for Microsoft ONNX Runtime issue #34408: download.onnxruntime.ai currently serves a *.azureedge.net
// TLS cert, breaking CocoaPods' curl download of onnxruntime-c. On EAS iOS builds, assemble the exact same
// Microsoft-signed onnxruntime.xcframework from the official Microsoft.ML.OnnxRuntime NuGet package into
// .ort-ios-pod/onnxruntime-c, which plugins/with-ort-local-pod.js wires into ios/Podfile.
// Remove this script, plugins/with-ort-local-pod.js, and the eas-build-pre-install hook once #34408 is fixed.

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ORT_VERSION = '1.30.0';
const NUPKG_URL = `https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/${ORT_VERSION}/microsoft.ml.onnxruntime.${ORT_VERSION}.nupkg`;
const EXPECTED_SHA512 =
  'xTgo+P2WWI1BrKQb91+G8YR1s/SFH07xZuc42kdgS2I6GLGOAKnMVhFqCk7nmce6L6ajho8wAcqixYAiwfE79g==';

const PODSPEC = {
  name: 'onnxruntime-c',
  version: ORT_VERSION,
  authors: { 'ONNX Runtime': 'onnxruntime@microsoft.com' },
  license: { type: 'MIT', file: 'LICENSE' },
  homepage: 'https://github.com/microsoft/onnxruntime',
  source: { http: 'file:///dev/null' },
  summary: 'ONNX Runtime C/C++ Pod',
  platforms: { ios: '15.1', osx: '14.0' },
  vendored_frameworks: 'onnxruntime.xcframework',
  static_framework: true,
  weak_frameworks: ['CoreML'],
  ios: {
    frameworks: ['CoreFoundation', 'Foundation', 'Network', 'Security', 'SystemConfiguration', 'UIKit'],
  },
  osx: {
    frameworks: ['CoreFoundation', 'Foundation', 'IOKit', 'Network', 'Security', 'SystemConfiguration'],
  },
  source_files: 'Headers/*.h',
  preserve_paths: ['LICENSE'],
  description: 'A pod for the ONNX Runtime C/C++ library.',
  libraries: 'c++',
  pod_target_xcconfig: {
    OTHER_CPLUSPLUSFLAGS: '-fvisibility=hidden -fvisibility-inlines-hidden',
  },
};

if (process.env.EAS_BUILD_PLATFORM !== 'ios' && !process.argv.includes('--force')) {
  process.exit(0);
}

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const podDir = path.join(appRoot, '.ort-ios-pod', 'onnxruntime-c');
const podspecPath = path.join(podDir, 'onnxruntime-c.podspec.json');

if (fs.existsSync(podspecPath)) {
  console.log(`[ort-ios-pod] Local onnxruntime-c ${ORT_VERSION} pod already present at ${podDir}`);
  process.exit(0);
}

const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ort-ios-pod-'));
try {
  const nupkgPath = path.join(tmpDir, `microsoft.ml.onnxruntime.${ORT_VERSION}.nupkg`);
  console.log(`[ort-ios-pod] Downloading official Microsoft.ML.OnnxRuntime ${ORT_VERSION} NuGet package...`);
  execFileSync('curl', ['-fL', '--retry', '3', '-o', nupkgPath, NUPKG_URL], { stdio: 'inherit' });

  const actualSha512 = createHash('sha512').update(fs.readFileSync(nupkgPath)).digest('base64');
  if (actualSha512 !== EXPECTED_SHA512) {
    throw new Error(`SHA-512 mismatch for ${NUPKG_URL}: expected ${EXPECTED_SHA512}, got ${actualSha512}`);
  }
  console.log('[ort-ios-pod] SHA-512 verified.');

  execFileSync('unzip', ['-q', nupkgPath, 'runtimes/ios/native/onnxruntime.xcframework.zip', 'LICENSE', '-d', tmpDir], {
    stdio: 'inherit',
  });
  execFileSync('unzip', ['-q', path.join(tmpDir, 'runtimes/ios/native/onnxruntime.xcframework.zip'), '-d', tmpDir], {
    stdio: 'inherit',
  });

  const headersDir = path.join(podDir, 'Headers');
  fs.mkdirSync(headersDir, { recursive: true });
  // Use cp -R to preserve macOS framework structure/symlinks cleanly.
  execFileSync('cp', ['-R', path.join(tmpDir, 'onnxruntime.xcframework'), path.join(podDir, 'onnxruntime.xcframework')], {
    stdio: 'inherit',
  });
  fs.copyFileSync(path.join(tmpDir, 'LICENSE'), path.join(podDir, 'LICENSE'));

  const srcHeadersDir = path.join(tmpDir, 'onnxruntime.xcframework/ios-arm64/onnxruntime.framework/Headers');
  const headerFiles = fs.readdirSync(srcHeadersDir).filter((name) => name.endsWith('.h'));
  if (headerFiles.length === 0) {
    throw new Error(`No header files found in ${srcHeadersDir}`);
  }
  for (const file of headerFiles) {
    fs.copyFileSync(path.join(srcHeadersDir, file), path.join(headersDir, file));
  }

  fs.writeFileSync(podspecPath, `${JSON.stringify(PODSPEC, null, 2)}\n`, 'utf8');
  console.log(`[ort-ios-pod] Prepared local onnxruntime-c ${ORT_VERSION} pod (${headerFiles.length} headers) at ${podDir}`);
} finally {
  fs.rmSync(tmpDir, { recursive: true, force: true });
}
