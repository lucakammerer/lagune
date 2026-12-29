#version 300 es
precision highp float;
uniform sampler2D pan; uniform vec2 size;
uniform float yaw, focal, horizon, deep, night, tilt;   // focal in px of width 1; horizon 0..1 from the top
out vec4 o;
float lum(vec3 c){return dot(c,vec3(.2126,.7152,.0722));}
void main(){
  vec2 p=vec2(gl_FragCoord.x,size.y-gl_FragCoord.y);
  float f=focal*size.x;
  float x=(p.x-.5*size.x)/f, y=(p.y-horizon*size.y)/f;       // y down
  float below=max(y,0.);
  if(y>0.) y=deep*(1.-exp(-y/deep));                        // the near water is stretched, the pier stays out
  float lon=yaw+atan(x), lat=-atan(y,sqrt(1.+x*x));
  vec2 uv=vec2(lon/6.2831853+.5,.5-lat/3.14159265);
  vec2 dx=dFdx(uv), dy=dFdy(uv);
  vec3 c=textureGrad(pan,uv,dx,dy).rgb;
  float L=lum(c);
  float w=smoothstep(-.002,.012,below);                      // water
  float d=smoothstep(0.,.75,below);
  // day: clearer, the violet goes to the blue of the lagoon, the water to petrol
  vec3 sky=pow(c,vec3(.82))*vec3(.945,1.02,1.025);
  float l=L; l=min(l,mix(1.,.50,smoothstep(.1,.8,below))+.25*max(0.,l-.5));  // the glare close by is not as strong
  float t=smoothstep(.12,.86,l);
  vec3 wat=mix(vec3(.03,.20,.225),vec3(.76,.91,.92),t);
  wat=mix(wat,c*vec3(.92,1.05,1.05),.45*(1.-d));
  wat=mix(wat,wat*vec3(.55,.98,.97)+vec3(0.,.045,.05),d*.7);
  vec3 day=mix(sky,wat,w);
  // dusk: the same place after the sun has gone
  float up=clamp((horizon*size.y-p.y)/(horizon*size.y),0.,1.);
  vec3 air=mix(vec3(.93,.66,.52),vec3(.55,.52,.60),smoothstep(0.,.17,up));
  air=mix(air,vec3(.16,.30,.38),smoothstep(.05,.27,up)); air=mix(air,vec3(.055,.135,.18),smoothstep(.45,1.,up));
  float land=1.-smoothstep(.30,.62,L-.0*up);
  vec3 ds=air*mix(.80,1.12,smoothstep(.45,.95,L));
  ds=mix(ds,mix(vec3(.035,.075,.09),air*.42,smoothstep(.12,.55,L)),land*(1.-smoothstep(.22,.42,up)));
  vec3 refl=mix(vec3(.90,.66,.54),vec3(.22,.42,.47),smoothstep(0.,.26,below)); refl=mix(refl,vec3(.05,.20,.235),smoothstep(.15,.8,below));
  vec3 dw=mix(vec3(.012,.055,.07),refl,smoothstep(.14,.80,l));
  vec3 dusk=mix(ds,dw,w);
  day=mix(day,dusk,night);
  // so that the evening sky has no steps
  float n=fract(sin(dot(p,vec2(12.9898,78.233)))*43758.5453);
  o=vec4(day+(n-.5)/140.*night,1.);
}
