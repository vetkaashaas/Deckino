// Android Play Console fixes for SDK 57 / Android 15-16:
// 1. Removes android:screenOrientation from MainActivity so Android large-screen devices (tablets/foldables) are not
//    restricted while iOS keeps "orientation": "portrait" in app.json.
// 2. Removes deprecated android:statusBarColor and android:navigationBarColor from AppTheme in values/styles.xml
//    (injected by @expo/config-plugins SystemBars.js; deprecated in Android 15, and edgeToEdgeEnabled=true already
//    configures transparent system bars at runtime).
// 3. Raises Gradle JVM heap to 4 GB so R8 (minifyReleaseWithR8) does not run out of heap space.
const { AndroidConfig, withAndroidManifest, withAndroidStyles, withGradleProperties } = require('@expo/config-plugins');

const DEPRECATED_STYLE_ITEMS = new Set([
  'android:statusBarColor',
  'android:navigationBarColor',
]);

module.exports = function withAndroidPlayFixes(config) {
  config = withAndroidManifest(config, (config) => {
    const mainActivity = AndroidConfig.Manifest.getMainActivityOrThrow(config.modResults);
    delete mainActivity.$['android:screenOrientation'];
    return config;
  });

  config = withAndroidStyles(config, (config) => {
    const styles = config.modResults.resources.style ?? [];
    const appTheme = styles.find((style) => style.$?.name === 'AppTheme');
    if (appTheme?.item) {
      appTheme.item = appTheme.item.filter((item) => !DEPRECATED_STYLE_ITEMS.has(item.$?.name));
    }
    return config;
  });

  config = withGradleProperties(config, (config) => {
    const existing = config.modResults.find((item) => item.type === 'property' && item.key === 'org.gradle.jvmargs');
    if (existing) {
      existing.value = '-Xmx4096m -XX:MaxMetaspaceSize=1024m';
    } else {
      config.modResults.push({
        type: 'property',
        key: 'org.gradle.jvmargs',
        value: '-Xmx4096m -XX:MaxMetaspaceSize=1024m',
      });
    }
    return config;
  });

  return config;
};
