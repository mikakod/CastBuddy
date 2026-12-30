"use strict";
(function () {
  var video = document.getElementById("video");
  var message = document.getElementById("message");
  var sound = document.getElementById("sound");
  var src = location.pathname.replace(/\/+$/, "") + "/index.m3u8";
  var RETRY_MS = 5000;
  var MAX_LAG = 15; // seconds behind live before jumping back to it
  var hls = null;

  function say(text) {
    message.textContent = text;
    message.hidden = !text;
  }

  function play() {
    var started = video.play();
    if (started) started.catch(function () { /* the controls are right there */ });
  }

  function offline() {
    if (hls) hls.destroy();
    hls = null;
    say("The stream is offline. It starts here by itself once it is back.");
    setTimeout(start, RETRY_MS);
  }

  function start() {
    if (window.Hls && Hls.isSupported()) {
      var recoveries = 0;
      hls = new Hls({
        liveSyncDurationCount: 2,
        maxBufferLength: 6,
        maxMaxBufferLength: 30,
        backBufferLength: 30, // hours of video would otherwise pile up in memory
      });
      hls.on(Hls.Events.MANIFEST_PARSED, function () { say(""); play(); });
      hls.on(Hls.Events.ERROR, function (_event, data) {
        if (!data.fatal) return;
        if (data.type === Hls.ErrorTypes.MEDIA_ERROR && recoveries++ < 3) hls.recoverMediaError();
        else offline();
      });
      hls.loadSource(src);
      hls.attachMedia(video);
    } else if (video.canPlayType("application/vnd.apple.mpegurl")) {
      video.onerror = offline; // older iPhones: only the built-in player
      video.onplaying = function () { say(""); };
      video.src = src;
      play();
    } else {
      say("This browser cannot play live streams. Add /index.m3u8 to the address and open it in VLC.");
    }
  }

  function catchUp() {
    if (!hls || video.paused) return;
    var live = hls.liveSyncPosition;
    var from = video.buffered.length ? video.buffered.start(0) : 0;
    // A stream that just started has a gap at the beginning, and hls.js can get
    // stuck in it. Go to where the video is.
    if (video.currentTime < from && video.readyState < 3) video.currentTime = from;
    // After a pause or a bad connection, continue live instead of forever late.
    else if (live && live - video.currentTime > MAX_LAG) video.currentTime = live;
  }

  // Browsers only autoplay without sound; one tap turns it on.
  function showSoundButton() { sound.hidden = !(video.muted && !video.paused); }
  sound.addEventListener("click", function () {
    video.muted = false;
    if (!video.volume) video.volume = 1;
  });
  ["playing", "pause", "volumechange"].forEach(function (event) {
    video.addEventListener(event, showSoundButton);
  });
  video.addEventListener("play", catchUp);
  setInterval(catchUp, 1000);

  start();
})();
