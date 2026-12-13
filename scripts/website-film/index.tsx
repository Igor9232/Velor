import React from 'react';
import {loadFont} from '@remotion/fonts';
import {
  AbsoluteFill, Composition, Easing, Img, interpolate, registerRoot,
  Sequence, staticFile, useCurrentFrame,
} from 'remotion';

const ink = '#0e2225';
const emerald = '#008e79';
const ease = Easing.bezier(.22, 1, .32, 1);
const glide = Easing.bezier(.6, 0, .22, 1);
const move = (frame: number, start: number, end: number, easing = ease) =>
  interpolate(frame, [start, end], [0, 1], {extrapolateLeft: 'clamp', extrapolateRight: 'clamp', easing});
const center: React.CSSProperties = {alignItems: 'center', justifyContent: 'center'};
const shadow = '0 35px 75px -30px rgba(0,42,37,.44), 0 8px 18px rgba(0,45,43,.12)';
const frameStyle: React.CSSProperties = {position: 'absolute', inset: 0, width: '100%', height: '100%'};

void loadFont({
  family: 'Manrope', url: staticFile('fonts/manrope-latin-wght-normal.woff2'),
  weight: '200 800', format: 'woff2',
});

function Atmosphere() {
  const frame = useCurrentFrame();
  return <AbsoluteFill style={{background: 'radial-gradient(ellipse at top,white 16%,#f4fcf9 52%,#c2f4ea)'}}>
    <Img src={staticFile('silk.svg')} style={{
      ...frameStyle, top: 60, transform: 'scale(' + (1.10 + .05 * Math.cos(frame / 78)) + ')',
      maskImage: 'linear-gradient(transparent,black 22%,black 60%,transparent)',
    }}/>
  </AbsoluteFill>;
}

function Logo({end = false}: {end?: boolean}) {
  const f = useCurrentFrame();
  const opener = end ? move(f, 0, 22) : .6 + .4 * move(f, 0, 18);
  const title = move(f, 8, 29);
  const tagline = move(f, 19, 39);
  const rise = end ? 0 : move(f, 30, 55, glide);
  return <AbsoluteFill style={{...center, transform: 'translateY(' + (-54 - 389 * rise) + 'px) scale(' + (1 - .5 * rise) + ')'}}>
    <div style={{display: 'flex', justifyContent: 'center', alignItems: 'center', gap: 34}}>
      <Img src={staticFile('logo.png')} style={{width: 188, opacity: opener,
        transform: 'translateX(' + (232 * (1 - title)) + 'px) rotate(' + (-13 * (1 - opener)) + 'deg) scale(' + (.76 + .24 * opener) + ')'}}/>
      <div style={{fontWeight: 800, fontSize: 190, letterSpacing: '-.063em', lineHeight: 1.1,
        opacity: title, clipPath: 'inset(0 ' + (100 - 100 * title) + '% 0 0)'}}>Velor</div>
    </div>
    {end && <div style={{position: 'absolute', top: 685, fontSize: 49, fontWeight: 620, letterSpacing: '-.04em',
      transform: 'translateY(' + (24 * (1 - tagline)) + 'px)', opacity: tagline * (1 - rise), color: '#365654'}}>
      velor.voidown.com
    </div>}
  </AbsoluteFill>;
}

function Heading({children}: {children: React.ReactNode}) {
  const f = useCurrentFrame();
  const enter = move(f, 0, 15);
  return <AbsoluteFill style={{...center, height: 190, opacity: enter,
    transform: 'translateY(' + (32 * (1 - enter)) + 'px)', fontWeight: 750, fontSize: 75, letterSpacing: '-.055em'}}>
    <div>{children}<span style={{color: emerald}}>.</span></div>
  </AbsoluteFill>;
}

function Cursor({x, y, pulse = 0}: {x: number; y: number; pulse?: number}) {
  return <div style={{position: 'absolute', left: x, top: y}}>
    <div style={{position: 'absolute', left: -28, top: -28, width: 56, height: 56, borderRadius: '50%',
      border: '2px solid #21ddb1', transform: 'scale(' + (pulse * 1.4) + ')', opacity: 1 - pulse}}/>
    <svg width="26" height="32" viewBox="0 0 26 32" style={{filter: 'drop-shadow(0 2px 3px #010f0e88)'}}>
      <path d="M2 2L23 18L13.5 19.5L9 29Z" strokeLinejoin="round" fill="white" stroke={ink} strokeWidth="1.8"/>
    </svg>
  </div>;
}

function WindowDemo() {
  const f = useCurrentFrame();
  const enter = move(f, 0, 30);
  const leave = move(f, 240, 260, glide);
  const find = move(f, 61, 70);
  const mark = move(f, 111, 121);
  const split = move(f, 186, 200);
  const magnify = move(f, 104, 139, glide) - move(f, 166, 189, glide);
  const select = move(f, 139, 165, glide);
  const point = move(f, 35, 57, glide);
  const towardText = move(f, 65, 103, glide);
  const dragStart = move(f, 113, 137, glide);
  const pointX = 731 + 404 * point - 1094 * towardText + 319 * dragStart + 377 * select;
  const pointY = 480 - 450 * point + 201 * towardText + 151 * dragStart;
  return <AbsoluteFill style={{perspective: 3000}}>
    <div style={{
      position: 'absolute', width: 1360, height: 718, left: 280, top: 245,
      transform: 'translateY(' + (430 * (1 - enter) + 650 * leave) + 'px) rotateX(' + (14 * (1 - enter) + 21 * leave) + 'deg) scale(' + (1.14 - .18 * (1 - enter) - .1 * leave) + ')',
      borderRadius: 19, overflow: 'hidden', boxShadow: shadow + ', 0 0 0 8px #ffffffbb',
      opacity: enter * (1 - leave),
    }}>
      <AbsoluteFill style={{transformOrigin: '40% 53%', transform: 'scale(' + (1 + .83 * magnify + .05 * move(f, 211, 255)) + ')'}}>
        <Img style={frameStyle} src={staticFile('screens/read.webp')}/>
        {find > 0 && <Img style={{...frameStyle, opacity: find}} src={staticFile('screens/find.webp')}/>}
        {mark > 0 && <AbsoluteFill style={{opacity: mark}}>
          <Img style={frameStyle} src={staticFile('screens/annotate.webp')}/>
          <Img src={staticFile('unmarked.webp')} style={{position: 'absolute', top: 367, left: 352,
            width: 386, height: 28, clipPath: 'inset(0 0 0 ' + (select * 100) + '%)'}}/>
        </AbsoluteFill>}
        {split > 0 && <Img style={{...frameStyle, opacity: split, transform: 'scale(' + (.96 + .04 * split) + ')'}} src={staticFile('screens/arrange.webp')}/>}
        {f > 32 && f < 181 && <AbsoluteFill style={{opacity: move(f, 32, 43) - move(f, 166, 180)}}>
          <Cursor x={pointX} y={pointY} pulse={f < 90 ? move(f, 58, 76) : move(f, 107, 126)}/>
        </AbsoluteFill>}
      </AbsoluteFill>
    </div>
  </AbsoluteFill>;
}

const inks = ['c','m','y','k'];
const swatches = ['#00bbea','#ff2188','#ffd91b','#09191c'];
function ColorProof() {
  const f = useCurrentFrame();
  const join = move(f, 73, 104, glide);
  const full = move(f, 98, 109);
  const leave = move(f, 147, 168, glide);
  return <AbsoluteFill style={{perspective: 2600, opacity: 1 - leave, transform: 'translateY(' + (450 * leave) + 'px)'}}>
    {inks.map((key, index) => {
      const appear = move(f, index * 6, 31 + index * 6);
      const spread = (index - 1.5) * (1 - join);
      const transform = 'translate(' + (spread * 302) + 'px,' + (560 * (1 - appear) + 8 * Math.abs(spread)) + 'px) rotateY(' + (-16 * (1 - join)) + 'deg) rotateZ(' + (8 * spread) + 'deg) scale(' + (.68 + .32 * join) + ')';
      return <div key={key} style={{
        position: 'absolute', top: 209, left: 360, width: 1200, height: 780, boxShadow: shadow, transform,
        background: '#fff', opacity: appear * (1 - full), border: '1px solid #b7cfc9', overflow: 'hidden',
      }}>
        <Img src={staticFile('plates/' + key + '.webp')} style={frameStyle}/>
        <div style={{...frameStyle, background: swatches[index], mixBlendMode: 'screen'}}/>
      </div>;
    })}
    <Img src={staticFile('plates/composite.webp')} style={{
      position: 'absolute', width: 1200, top: 209, left: 360, boxShadow: shadow,
      opacity: full, transform: 'scale(' + (1 + .045 * move(f, 103, 155)) + ')',
    }}/>
  </AbsoluteFill>;
}

function Film() {
  return <AbsoluteFill style={{fontFamily: 'Manrope, sans-serif', color: ink, backgroundColor: '#f4fcfa'}}>
    <Atmosphere/>
    <Sequence name="Opening" from={0} durationInFrames={99}><Logo/></Sequence>
    <Sequence name="Velor desktop" from={41} durationInFrames={260}><WindowDemo/></Sequence>
    <Sequence name="Search" from={99} durationInFrames={52}><Heading>Find a phrase</Heading></Sequence>
    <Sequence name="Annotate" from={151} durationInFrames={75}><Heading>Highlight a line</Heading></Sequence>
    <Sequence name="Organize" from={226} durationInFrames={60}><Heading>Split the guide</Heading></Sequence>
    <Sequence name="Prepress title" from={286} durationInFrames={159}><Heading>Preview each ink</Heading></Sequence>
    <Sequence name="CMYK" from={286} durationInFrames={168}><ColorProof/></Sequence>
    <Sequence name="Get Velor" from={447} durationInFrames={78}><Logo end/></Sequence>
  </AbsoluteFill>;
}

const Root = () => <Composition
  id="Velor" component={Film} width={1920} height={1080} fps={30} durationInFrames={525}
/>;
registerRoot(Root);
