// Run in Chromium on the isolated Easy Connect browser lab. See docs/VERIFICATION.md.
// This script drives the actual scanner UI with a canvas stream and delayed detector.
(async () => {
  const find = selector => document.querySelector('.scanner ' + selector);
  if (location.hostname !== '127.0.0.1' || !find('video')) {
    throw Error('Open the loopback lab, select Scan a QR code and choose Hikvision.');
  }

  const button = name => Array.from(document.querySelectorAll('.connect-dialog button'))
    .find(node => node.offsetWidth && !node.disabled && node.innerText.trim() === name);
  const paint = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  const check = (ok, message) => { if (!ok) throw Error(message); };
  async function until(ready, message) {
    const deadline = performance.now() + 5000;
    while (!ready()) {
      check(performance.now() < deadline, message);
      await paint();
    }
  }
  async function click(name) {
    await until(() => button(name), 'Missing button ' + name);
    button(name).click();
    await paint();
  }

  const devices = navigator.mediaDevices;
  const capture = Object.getOwnPropertyDescriptor(devices, 'getUserMedia');
  const detector = Object.getOwnPropertyDescriptor(window, 'BarcodeDetector');
  const restore = (object, key, original) => {
    if (original) Object.defineProperty(object, key, original);
    else delete object[key];
  };
  const streams = [];
  function stream() {
    const canvas = document.createElement('canvas');
    const media = canvas.captureStream(5);
    canvas.getContext('2d').fillRect(0, 0, canvas.width, canvas.height);
    streams.push(media);
    return media;
  }
  const ended = media => media.getTracks().every(track => track.readyState === 'ended');
  const stopped = media => ended(media) && !find('video')?.srcObject && button('Scan with camera');
  const pending = [];
  const detections = [];
  const label = [{ rawValue: 'www.hik-connect.com X12345678' }];
  async function start() {
    await click('Scan with camera');
    check(pending.length === 1, 'Expected one camera request');
    return pending.shift();
  }
  const completed = [];
  try {
    Object.defineProperty(devices, 'getUserMedia', { configurable: true, value: options => {
      check(options.audio === false, 'The scanner requested audio');
      return new Promise((resolve, reject) => pending.push({ resolve, reject }));
    } });
    Object.defineProperty(window, 'BarcodeDetector', { configurable: true, value: class {
      detect() { return new Promise(resolve => detections.push(resolve)); }
    } });

    const old = await start();
    await click('Stop camera');
    const latest = await start();
    const first = stream(), second = stream();
    latest.resolve(second);
    await until(() => detections.length, 'No frame reached the detector');
    old.resolve(first);
    await paint();
    check(ended(first) && !ended(second) && find('video').srcObject === second, 'Old permission replaced the new camera');
    completed.push('late permission');

    await click('Stop camera');
    detections.shift()(label);
    await paint();
    check(stopped(second), 'A stale frame selected a camera or left a running track');
    completed.push('late frame');

    const late = await start();
    window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }));
    const hidden = stream();
    late.resolve(hidden);
    await paint();
    check(stopped(hidden), 'Camera restarted on a hidden page');
    completed.push('page hide');

    const video = find('video');
    const playback = stream();
    try {
      video.play = async () => { throw new DOMException('Synthetic playback failure', 'NotSupportedError'); };
      (await start()).resolve(playback);
      await until(() => stopped(playback) && find('.error'), 'Playback error did not release the camera');
      completed.push('playback error');
    } finally {
      delete video.play;
    }

    (await start()).reject(new DOMException('Synthetic permission denial', 'NotAllowedError'));
    await until(() => find('.error') && button('Choose a photo') && find('.serial-entry input'), 'No fallback after denial');
    completed.push('permission denial');

    const photo = await new Promise(resolve => document.createElement('canvas').toBlob(resolve));
    const files = new DataTransfer();
    files.items.add(new File([photo], 'synthetic.png', { type: 'image/png' }));
    const input = find('input[type=file]');
    input.files = files.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));
    await until(() => detections.length, 'No photo reached the detector');
    const serial = find('.serial-entry input');
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(serial, 'Z87654321');
    serial.dispatchEvent(new Event('input', { bubbles: true }));
    await click('Use this serial number');
    detections.shift()(label);
    await paint();
    check(document.querySelector('.connect-dialog .facts code')?.textContent.endsWith('4321'), 'Photo replaced the typed serial');
    completed.push('late photo');
    await click('Read another label');
    return completed;
  } finally {
    streams.forEach(media => media.getTracks().forEach(track => track.stop()));
    restore(devices, 'getUserMedia', capture);
    restore(window, 'BarcodeDetector', detector);
  }
})();
