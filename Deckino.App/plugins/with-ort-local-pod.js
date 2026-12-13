// Points CocoaPods at the local Microsoft NuGet-extracted onnxruntime-c pod prepared by scripts/setup-ort-ios-pod.mjs
// (workaround for Microsoft ONNX Runtime issue #34408: download.onnxruntime.ai TLS certificate mismatch).
const { withDangerousMod } = require('@expo/config-plugins');
const { mergeContents } = require('@expo/config-plugins/build/utils/generateCode');
const fs = require('fs');
const path = require('path');

module.exports = function withOrtLocalPod(config) {
  return withDangerousMod(config, [
    'ios',
    (config) => {
      const podFilePath = path.join(config.modRequest.platformProjectRoot, 'Podfile');
      const contents = fs.readFileSync(podFilePath, 'utf8');
      const updated = mergeContents({
        src: contents,
        newSrc: [
          "  ort_local_pod = File.expand_path('../.ort-ios-pod/onnxruntime-c', __dir__)",
          "  if File.exist?(File.join(ort_local_pod, 'onnxruntime-c.podspec.json'))",
          "    pod 'onnxruntime-c', :path => ort_local_pod",
          "  elsif ENV['EAS_BUILD_PLATFORM'] == 'ios'",
          '    raise "Expected local onnxruntime-c pod at #{ort_local_pod} (setup-ort-ios-pod.mjs did not run)"',
          '  end',
        ].join('\n'),
        tag: 'deckino-ort-local-pod',
        anchor: /^target.+do$/,
        offset: 1,
        comment: '  # deckino-ort-local-pod',
      }).contents;
      fs.writeFileSync(podFilePath, updated, 'utf8');
      return config;
    },
  ]);
};
