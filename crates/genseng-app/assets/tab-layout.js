(function (root) {
  function tabLayout(width, ids, active, pinned = []) {
    const pins = new Set(pinned);
    const normal = ids.filter((id) => !pins.has(id)).length;
    const available = Math.max(0, width) - pins.size * 40 - Math.max(0, ids.length - 1) * 2;
    const size = Math.min(240, Math.max(48, available / Math.max(1, normal)));
    return {
      visible: ids,
      width: size,
      widths: ids.map((id) => (pins.has(id) ? 40 : size)),
      compact: size < 92,
      hidden: 0,
    };
  }
  function tabPresentation(tab, width, hasIcon) {
    const compact = !!tab.pinned || width < 92;
    const loading = !!tab.loading;
    return {
      compact,
      showTitle: !compact,
      showIcon: !loading && !!hasIcon,
      showFallback: loading || !hasIcon,
    };
  }
  root.tabLayout = tabLayout;
  root.tabPresentation = tabPresentation;
})(globalThis);
