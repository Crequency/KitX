export default class LoadingAnimationManager {
  constructor() {
    this.allAnimations = [
      "circle",
      "circle-side",
      "arrow-circle",
      "ball-scale",
      "ball-circle",
      "rectangle",
      "heart",
      "ball-rotate",
      "ball-pulse",
      "jumping",
      "satellite",
    ];

    this.animations = [
      "circle",
      "circle-side",
      "arrow-circle",
      "ball-scale",
      "ball-circle",
      "rectangle",
      "ball-rotate",
      "ball-pulse",
      "satellite",
    ];
  }

  beginLoadingAnimation() {
    this.using = 1;

    this.timer = setInterval(() => {
      this.changeLoadingAnimation();
    }, 2000);
  }

  changeLoadingAnimation() {
    this.using += 1;
    if (this.using >= this.animations.length) this.using = 0;

    var animator = document.getElementById("loading_animator");
    if (animator != null)
      animator.setAttribute("data-loader", this.animations[this.using]);
  }

  stopLoadingAnimation() {
    clearInterval(this.timer);

    const animator = document.getElementById("loading_animator");
    animator && animator.remove();
    const tip = document.getElementById("loading_tip");
    tip && tip.remove();
  }
}
