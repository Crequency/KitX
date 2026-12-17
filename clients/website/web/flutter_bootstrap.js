// prettier-ignore
{{flutter_js}}
// prettier-ignore
{{flutter_build_config}}

const console_greeting = new Promise(async (resolve, reject) => {
  const module_console = await import("./scripts/console.min.js");
  new module_console.default().badge("KitX Website", "v1.2.2");
  new module_console.default().hello();
});

_flutter.loader.load({
  onEntrypointLoaded: async function (engineInitializer) {
    const appRunner = await engineInitializer.initializeEngine();
    await appRunner.runApp();

    console.log("Flutter app is running.");

    const module_animation = await import(
      "./scripts/animation/loading-manager.min.js"
    );
    const loadingAnimationManager = new module_animation.default();
    loadingAnimationManager.stopLoadingAnimation();
  },
});
