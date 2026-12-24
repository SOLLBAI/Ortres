//! The HTML and SVG attributes of `property-information` 7.2.0: their names in the tree, their names
//! in HTML and how their values read. (MIT license, Copyright (c) Titus Wormer.)

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

/// `property=attribute`, then for some `=` and flags: `b` boolean, `n` number, `s` separated by
/// spaces, `c` by commas, `x` by either.
const HTML: &str = "\
ariaActiveDescendant=aria-activedescendant ariaAtomic=aria-atomic \
ariaAutoComplete=aria-autocomplete ariaBusy=aria-busy ariaChecked=aria-checked \
ariaColCount=aria-colcount=n ariaColIndex=aria-colindex=n ariaColSpan=aria-colspan=n \
ariaControls=aria-controls=s ariaCurrent=aria-current ariaDescribedBy=aria-describedby=s \
ariaDetails=aria-details ariaDisabled=aria-disabled ariaDropEffect=aria-dropeffect=s \
ariaErrorMessage=aria-errormessage ariaExpanded=aria-expanded ariaFlowTo=aria-flowto=s \
ariaGrabbed=aria-grabbed ariaHasPopup=aria-haspopup ariaHidden=aria-hidden \
ariaInvalid=aria-invalid ariaKeyShortcuts=aria-keyshortcuts ariaLabel=aria-label \
ariaLabelledBy=aria-labelledby=s ariaLevel=aria-level=n ariaLive=aria-live ariaModal=aria-modal \
ariaMultiLine=aria-multiline ariaMultiSelectable=aria-multiselectable \
ariaOrientation=aria-orientation ariaOwns=aria-owns=s ariaPlaceholder=aria-placeholder \
ariaPosInSet=aria-posinset=n ariaPressed=aria-pressed ariaReadOnly=aria-readonly \
ariaRelevant=aria-relevant ariaRequired=aria-required ariaRoleDescription=aria-roledescription=s \
ariaRowCount=aria-rowcount=n ariaRowIndex=aria-rowindex=n ariaRowSpan=aria-rowspan=n \
ariaSelected=aria-selected ariaSetSize=aria-setsize=n ariaSort=aria-sort \
ariaValueMax=aria-valuemax=n ariaValueMin=aria-valuemin=n ariaValueNow=aria-valuenow=n \
ariaValueText=aria-valuetext role=role abbr=abbr accept=accept=c acceptCharset=accept-charset=s \
accessKey=accesskey=s action=action allow=allow allowFullScreen=allowfullscreen=b \
allowPaymentRequest=allowpaymentrequest=b allowUserMedia=allowusermedia=b alpha=alpha=b alt=alt \
as=as async=async=b autoCapitalize=autocapitalize autoComplete=autocomplete=s \
autoFocus=autofocus=b autoPlay=autoplay=b blocking=blocking=s capture=capture charSet=charset \
checked=checked=b cite=cite className=class=s closedBy=closedby colorSpace=colorspace \
cols=cols=n colSpan=colspan=n command=command commandFor=commandfor content=content \
contentEditable=contenteditable controls=controls=b controlsList=controlslist=s coords=coords=nc \
crossOrigin=crossorigin data=data dateTime=datetime decoding=decoding default=default=b \
defer=defer=b dir=dir dirName=dirname disabled=disabled=b download=download=b \
draggable=draggable encType=enctype enterKeyHint=enterkeyhint fetchPriority=fetchpriority \
form=form formAction=formaction formEncType=formenctype formMethod=formmethod \
formNoValidate=formnovalidate=b formTarget=formtarget headers=headers=s height=height=n \
hidden=hidden=b high=high=n href=href hrefLang=hreflang htmlFor=for=s httpEquiv=http-equiv=s \
id=id imageSizes=imagesizes imageSrcSet=imagesrcset inert=inert=b inputMode=inputmode \
integrity=integrity is=is isMap=ismap=b itemId=itemid itemProp=itemprop=s itemRef=itemref=s \
itemScope=itemscope=b itemType=itemtype=s kind=kind label=label lang=lang language=language \
list=list loading=loading loop=loop=b low=low=n manifest=manifest max=max maxLength=maxlength=n \
media=media method=method min=min minLength=minlength=n multiple=multiple=b muted=muted=b \
name=name nonce=nonce noModule=nomodule=b noValidate=novalidate=b onAbort=onabort \
onAfterPrint=onafterprint onAuxClick=onauxclick onBeforeMatch=onbeforematch \
onBeforePrint=onbeforeprint onBeforeToggle=onbeforetoggle onBeforeUnload=onbeforeunload \
onBlur=onblur onCancel=oncancel onCanPlay=oncanplay onCanPlayThrough=oncanplaythrough \
onChange=onchange onClick=onclick onClose=onclose onContextLost=oncontextlost \
onContextMenu=oncontextmenu onContextRestored=oncontextrestored onCopy=oncopy \
onCueChange=oncuechange onCut=oncut onDblClick=ondblclick onDrag=ondrag onDragEnd=ondragend \
onDragEnter=ondragenter onDragExit=ondragexit onDragLeave=ondragleave onDragOver=ondragover \
onDragStart=ondragstart onDrop=ondrop onDurationChange=ondurationchange onEmptied=onemptied \
onEnded=onended onError=onerror onFocus=onfocus onFormData=onformdata onHashChange=onhashchange \
onInput=oninput onInvalid=oninvalid onKeyDown=onkeydown onKeyPress=onkeypress onKeyUp=onkeyup \
onLanguageChange=onlanguagechange onLoad=onload onLoadedData=onloadeddata \
onLoadedMetadata=onloadedmetadata onLoadEnd=onloadend onLoadStart=onloadstart \
onMessage=onmessage onMessageError=onmessageerror onMouseDown=onmousedown \
onMouseEnter=onmouseenter onMouseLeave=onmouseleave onMouseMove=onmousemove \
onMouseOut=onmouseout onMouseOver=onmouseover onMouseUp=onmouseup onOffline=onoffline \
onOnline=ononline onPageHide=onpagehide onPageShow=onpageshow onPaste=onpaste onPause=onpause \
onPlay=onplay onPlaying=onplaying onPopState=onpopstate onProgress=onprogress \
onRateChange=onratechange onRejectionHandled=onrejectionhandled onReset=onreset \
onResize=onresize onScroll=onscroll onScrollEnd=onscrollend \
onSecurityPolicyViolation=onsecuritypolicyviolation onSeeked=onseeked onSeeking=onseeking \
onSelect=onselect onSlotChange=onslotchange onStalled=onstalled onStorage=onstorage \
onSubmit=onsubmit onSuspend=onsuspend onTimeUpdate=ontimeupdate onToggle=ontoggle \
onUnhandledRejection=onunhandledrejection onUnload=onunload onVolumeChange=onvolumechange \
onWaiting=onwaiting onWheel=onwheel open=open=b optimum=optimum=n pattern=pattern ping=ping=s \
placeholder=placeholder playsInline=playsinline=b popover=popover popoverTarget=popovertarget \
popoverTargetAction=popovertargetaction poster=poster preload=preload readOnly=readonly=b \
referrerPolicy=referrerpolicy rel=rel=s required=required=b reversed=reversed=b rows=rows=n \
rowSpan=rowspan=n sandbox=sandbox=s scope=scope scoped=scoped=b seamless=seamless=b \
selected=selected=b shadowRootClonable=shadowrootclonable=b \
shadowRootCustomElementRegistry=shadowrootcustomelementregistry=b \
shadowRootDelegatesFocus=shadowrootdelegatesfocus=b shadowRootMode=shadowrootmode \
shadowRootSerializable=shadowrootserializable=b shape=shape size=size=n sizes=sizes slot=slot \
span=span=n spellCheck=spellcheck src=src srcDoc=srcdoc srcLang=srclang srcSet=srcset \
start=start=n step=step style=style tabIndex=tabindex=n target=target title=title \
translate=translate type=type typeMustMatch=typemustmatch=b useMap=usemap value=value \
width=width=n wrap=wrap writingSuggestions=writingsuggestions align=align aLink=alink \
archive=archive=s axis=axis background=background bgColor=bgcolor border=border=n \
borderColor=bordercolor bottomMargin=bottommargin=n cellPadding=cellpadding \
cellSpacing=cellspacing char=char charOff=charoff classId=classid clear=clear code=code \
codeBase=codebase codeType=codetype color=color compact=compact=b declare=declare=b event=event \
face=face frame=frame frameBorder=frameborder hSpace=hspace=n leftMargin=leftmargin=n link=link \
longDesc=longdesc lowSrc=lowsrc marginHeight=marginheight=n marginWidth=marginwidth=n \
noResize=noresize=b noHref=nohref=b noShade=noshade=b noWrap=nowrap=b object=object \
profile=profile prompt=prompt rev=rev rightMargin=rightmargin=n rules=rules scheme=scheme \
scrolling=scrolling standby=standby summary=summary text=text topMargin=topmargin=n \
valueType=valuetype version=version vAlign=valign vLink=vlink vSpace=vspace=n \
allowTransparency=allowtransparency autoCorrect=autocorrect autoSave=autosave \
credentialless=credentialless=b disablePictureInPicture=disablepictureinpicture=b \
disableRemotePlayback=disableremoteplayback=b exportParts=exportparts=c part=part=s \
prefix=prefix property=property results=results=n security=security unselectable=unselectable \
xLinkActuate=xlink:actuate xLinkArcRole=xlink:arcrole xLinkHref=xlink:href xLinkRole=xlink:role \
xLinkShow=xlink:show xLinkTitle=xlink:title xLinkType=xlink:type xmlnsXLink=xmlns:xlink \
xmlns=xmlns xmlBase=xml:base xmlLang=xml:lang xmlSpace=xml:space";

/// The same for the SVG elements.
const SVG: &str = "\
ariaActiveDescendant=aria-activedescendant ariaAtomic=aria-atomic \
ariaAutoComplete=aria-autocomplete ariaBusy=aria-busy ariaChecked=aria-checked \
ariaColCount=aria-colcount=n ariaColIndex=aria-colindex=n ariaColSpan=aria-colspan=n \
ariaControls=aria-controls=s ariaCurrent=aria-current ariaDescribedBy=aria-describedby=s \
ariaDetails=aria-details ariaDisabled=aria-disabled ariaDropEffect=aria-dropeffect=s \
ariaErrorMessage=aria-errormessage ariaExpanded=aria-expanded ariaFlowTo=aria-flowto=s \
ariaGrabbed=aria-grabbed ariaHasPopup=aria-haspopup ariaHidden=aria-hidden \
ariaInvalid=aria-invalid ariaKeyShortcuts=aria-keyshortcuts ariaLabel=aria-label \
ariaLabelledBy=aria-labelledby=s ariaLevel=aria-level=n ariaLive=aria-live ariaModal=aria-modal \
ariaMultiLine=aria-multiline ariaMultiSelectable=aria-multiselectable \
ariaOrientation=aria-orientation ariaOwns=aria-owns=s ariaPlaceholder=aria-placeholder \
ariaPosInSet=aria-posinset=n ariaPressed=aria-pressed ariaReadOnly=aria-readonly \
ariaRelevant=aria-relevant ariaRequired=aria-required ariaRoleDescription=aria-roledescription=s \
ariaRowCount=aria-rowcount=n ariaRowIndex=aria-rowindex=n ariaRowSpan=aria-rowspan=n \
ariaSelected=aria-selected ariaSetSize=aria-setsize=n ariaSort=aria-sort \
ariaValueMax=aria-valuemax=n ariaValueMin=aria-valuemin=n ariaValueNow=aria-valuenow=n \
ariaValueText=aria-valuetext role=role about=about=x accentHeight=accent-height=n \
accumulate=accumulate additive=additive alignmentBaseline=alignment-baseline \
alphabetic=alphabetic=n amplitude=amplitude=n arabicForm=arabic-form ascent=ascent=n \
attributeName=attributeName attributeType=attributeType azimuth=azimuth=n bandwidth=bandwidth \
baselineShift=baseline-shift baseFrequency=baseFrequency baseProfile=baseProfile bbox=bbox \
begin=begin bias=bias=n by=by calcMode=calcMode capHeight=cap-height=n className=class=s \
clip=clip clipPath=clip-path clipPathUnits=clipPathUnits clipRule=clip-rule color=color \
colorInterpolation=color-interpolation colorInterpolationFilters=color-interpolation-filters \
colorProfile=color-profile colorRendering=color-rendering content=content \
contentScriptType=contentScriptType contentStyleType=contentStyleType crossOrigin=crossorigin \
cursor=cursor cx=cx cy=cy d=d dataType=datatype defaultAction=defaultAction descent=descent=n \
diffuseConstant=diffuseConstant=n direction=direction display=display dur=dur divisor=divisor=n \
dominantBaseline=dominant-baseline download=download=b dx=dx dy=dy edgeMode=edgeMode \
editable=editable elevation=elevation=n enableBackground=enable-background end=end event=event \
exponent=exponent=n externalResourcesRequired=externalResourcesRequired fill=fill \
fillOpacity=fill-opacity=n fillRule=fill-rule filter=filter filterRes=filterRes \
filterUnits=filterUnits floodColor=flood-color floodOpacity=flood-opacity focusable=focusable \
focusHighlight=focusHighlight fontFamily=font-family fontSize=font-size \
fontSizeAdjust=font-size-adjust fontStretch=font-stretch fontStyle=font-style \
fontVariant=font-variant fontWeight=font-weight format=format fr=fr from=from fx=fx fy=fy \
g1=g1=c g2=g2=c glyphName=glyph-name=c glyphOrientationHorizontal=glyph-orientation-horizontal \
glyphOrientationVertical=glyph-orientation-vertical glyphRef=glyphRef \
gradientTransform=gradientTransform gradientUnits=gradientUnits handler=handler \
hanging=hanging=n hatchContentUnits=hatchContentUnits hatchUnits=hatchUnits height=height \
href=href hrefLang=hreflang horizAdvX=horiz-adv-x=n horizOriginX=horiz-origin-x=n \
horizOriginY=horiz-origin-y=n id=id ideographic=ideographic=n imageRendering=image-rendering \
initialVisibility=initialVisibility in=in in2=in2 intercept=intercept=n k=k=n k1=k1=n k2=k2=n \
k3=k3=n k4=k4=n kernelMatrix=kernelMatrix=x kernelUnitLength=kernelUnitLength \
keyPoints=keyPoints keySplines=keySplines keyTimes=keyTimes kerning=kerning lang=lang \
lengthAdjust=lengthAdjust letterSpacing=letter-spacing lightingColor=lighting-color \
limitingConeAngle=limitingConeAngle=n local=local markerEnd=marker-end markerMid=marker-mid \
markerStart=marker-start markerHeight=markerHeight markerUnits=markerUnits \
markerWidth=markerWidth mask=mask maskContentUnits=maskContentUnits maskType=mask-type \
maskUnits=maskUnits mathematical=mathematical max=max media=media \
mediaCharacterEncoding=mediaCharacterEncoding mediaContentEncodings=mediaContentEncodings \
mediaSize=mediaSize=n mediaTime=mediaTime method=method min=min mode=mode name=name \
navDown=nav-down navDownLeft=nav-down-left navDownRight=nav-down-right navLeft=nav-left \
navNext=nav-next navPrev=nav-prev navRight=nav-right navUp=nav-up navUpLeft=nav-up-left \
navUpRight=nav-up-right numOctaves=numOctaves observer=observer offset=offset onAbort=onabort \
onActivate=onactivate onAfterPrint=onafterprint onBeforePrint=onbeforeprint onBegin=onbegin \
onCancel=oncancel onCanPlay=oncanplay onCanPlayThrough=oncanplaythrough onChange=onchange \
onClick=onclick onClose=onclose onCopy=oncopy onCueChange=oncuechange onCut=oncut \
onDblClick=ondblclick onDrag=ondrag onDragEnd=ondragend onDragEnter=ondragenter \
onDragExit=ondragexit onDragLeave=ondragleave onDragOver=ondragover onDragStart=ondragstart \
onDrop=ondrop onDurationChange=ondurationchange onEmptied=onemptied onEnd=onend onEnded=onended \
onError=onerror onFocus=onfocus onFocusIn=onfocusin onFocusOut=onfocusout \
onHashChange=onhashchange onInput=oninput onInvalid=oninvalid onKeyDown=onkeydown \
onKeyPress=onkeypress onKeyUp=onkeyup onLoad=onload onLoadedData=onloadeddata \
onLoadedMetadata=onloadedmetadata onLoadStart=onloadstart onMessage=onmessage \
onMouseDown=onmousedown onMouseEnter=onmouseenter onMouseLeave=onmouseleave \
onMouseMove=onmousemove onMouseOut=onmouseout onMouseOver=onmouseover onMouseUp=onmouseup \
onMouseWheel=onmousewheel onOffline=onoffline onOnline=ononline onPageHide=onpagehide \
onPageShow=onpageshow onPaste=onpaste onPause=onpause onPlay=onplay onPlaying=onplaying \
onPopState=onpopstate onProgress=onprogress onRateChange=onratechange onRepeat=onrepeat \
onReset=onreset onResize=onresize onScroll=onscroll onSeeked=onseeked onSeeking=onseeking \
onSelect=onselect onShow=onshow onStalled=onstalled onStorage=onstorage onSubmit=onsubmit \
onSuspend=onsuspend onTimeUpdate=ontimeupdate onToggle=ontoggle onUnload=onunload \
onVolumeChange=onvolumechange onWaiting=onwaiting onZoom=onzoom opacity=opacity \
operator=operator order=order orient=orient orientation=orientation origin=origin \
overflow=overflow overlay=overlay overlinePosition=overline-position=n \
overlineThickness=overline-thickness=n paintOrder=paint-order panose1=panose-1 path=path \
pathLength=pathLength=n patternContentUnits=patternContentUnits \
patternTransform=patternTransform patternUnits=patternUnits phase=phase ping=ping=s pitch=pitch \
playbackOrder=playbackorder pointerEvents=pointer-events points=points pointsAtX=pointsAtX=n \
pointsAtY=pointsAtY=n pointsAtZ=pointsAtZ=n preserveAlpha=preserveAlpha \
preserveAspectRatio=preserveAspectRatio primitiveUnits=primitiveUnits propagate=propagate \
property=property=x r=r radius=radius referrerPolicy=referrerpolicy refX=refX refY=refY \
rel=rel=x rev=rev=x renderingIntent=rendering-intent repeatCount=repeatCount repeatDur=repeatDur \
requiredExtensions=requiredExtensions=x requiredFeatures=requiredFeatures=x \
requiredFonts=requiredFonts=x requiredFormats=requiredFormats=x resource=resource \
restart=restart result=result rotate=rotate rx=rx ry=ry scale=scale seed=seed \
shapeRendering=shape-rendering side=side slope=slope snapshotTime=snapshotTime \
specularConstant=specularConstant=n specularExponent=specularExponent=n \
spreadMethod=spreadMethod spacing=spacing startOffset=startOffset stdDeviation=stdDeviation \
stemh=stemh stemv=stemv stitchTiles=stitchTiles stopColor=stop-color stopOpacity=stop-opacity \
strikethroughPosition=strikethrough-position=n strikethroughThickness=strikethrough-thickness=n \
string=string stroke=stroke strokeDashArray=stroke-dasharray=x \
strokeDashOffset=stroke-dashoffset strokeLineCap=stroke-linecap strokeLineJoin=stroke-linejoin \
strokeMiterLimit=stroke-miterlimit=n strokeOpacity=stroke-opacity=n strokeWidth=stroke-width \
style=style surfaceScale=surfaceScale=n syncBehavior=syncBehavior \
syncBehaviorDefault=syncBehaviorDefault syncMaster=syncMaster syncTolerance=syncTolerance \
syncToleranceDefault=syncToleranceDefault systemLanguage=systemLanguage=x tabIndex=tabindex=n \
tableValues=tableValues target=target targetX=targetX=n targetY=targetY=n textAnchor=text-anchor \
textDecoration=text-decoration textRendering=text-rendering textLength=textLength \
timelineBegin=timelinebegin title=title transformBehavior=transformBehavior type=type \
typeOf=typeof=x to=to transform=transform transformOrigin=transform-origin u1=u1 u2=u2 \
underlinePosition=underline-position=n underlineThickness=underline-thickness=n unicode=unicode \
unicodeBidi=unicode-bidi unicodeRange=unicode-range unitsPerEm=units-per-em=n values=values \
vAlphabetic=v-alphabetic=n vMathematical=v-mathematical=n vectorEffect=vector-effect \
vHanging=v-hanging=n vIdeographic=v-ideographic=n version=version vertAdvY=vert-adv-y=n \
vertOriginX=vert-origin-x=n vertOriginY=vert-origin-y=n viewBox=viewBox viewTarget=viewTarget \
visibility=visibility width=width widths=widths wordSpacing=word-spacing \
writingMode=writing-mode x=x x1=x1 x2=x2 xChannelSelector=xChannelSelector xHeight=x-height=n \
y=y y1=y1 y2=y2 yChannelSelector=yChannelSelector z=z zoomAndPan=zoomAndPan \
xLinkActuate=xlink:actuate xLinkArcRole=xlink:arcrole xLinkHref=xlink:href xLinkRole=xlink:role \
xLinkShow=xlink:show xLinkTitle=xlink:title xLinkType=xlink:type xmlnsXLink=xmlns:xlink \
xmlns=xmlns xmlBase=xml:base xmlLang=xml:lang xmlSpace=xml:space";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyInfo {
    pub property: Cow<'static, str>,
    pub attribute: Cow<'static, str>,
    flags: &'static str,
}

impl PropertyInfo {
    pub fn is_boolean(&self) -> bool {
        self.flags.contains('b')
    }

    pub fn is_number(&self) -> bool {
        self.flags.contains('n')
    }

    pub fn is_space_separated(&self) -> bool {
        self.flags.contains('s')
    }

    pub fn is_comma_separated(&self) -> bool {
        self.flags.contains('c')
    }

    pub fn is_comma_or_space_separated(&self) -> bool {
        self.flags.contains('x')
    }
}

type Schema = HashMap<String, PropertyInfo>;

fn schema(table: &'static str) -> Schema {
    let mut schema = Schema::new();
    for entry in table.split(' ') {
        let mut parts = entry.split('=');
        let property = parts.next().unwrap_or_default();
        let attribute = parts.next().unwrap_or_default();
        let info = PropertyInfo {
            property: property.into(),
            attribute: attribute.into(),
            flags: parts.next().unwrap_or_default(),
        };
        schema.insert(attribute.to_lowercase(), info.clone());
        schema.insert(property.to_lowercase(), info);
    }
    schema
}

static HTML_SCHEMA: LazyLock<Schema> = LazyLock::new(|| schema(HTML));
static SVG_SCHEMA: LazyLock<Schema> = LazyLock::new(|| schema(SVG));

/// `data-foo-bar` as `dataFooBar`.
fn data_property(rest: &str) -> String {
    let mut property = "data".to_owned();
    let mut characters = rest.chars().peekable();
    let mut is_first = true;
    while let Some(character) = characters.next() {
        match characters.peek() {
            Some(next) if character == '-' && next.is_ascii_lowercase() => {
                property.push(next.to_ascii_uppercase());
                characters.next();
            }
            _ if is_first => property.push(character.to_ascii_uppercase()),
            _ => property.push(character),
        }
        is_first = false;
    }
    property
}

/// `dataFooBar` as `data-foo-bar`.
fn data_attribute(rest: &str) -> String {
    let mut dashed = String::new();
    for character in rest.chars() {
        if character.is_ascii_uppercase() {
            dashed.push('-');
        }
        dashed.push(character.to_ascii_lowercase());
    }
    let separator = if dashed.starts_with('-') { "" } else { "-" };
    format!("data{separator}{dashed}")
}

/// `find`: the attribute that `name`, in either spelling, stands for.
pub fn find_property(name: &str, is_svg: bool) -> PropertyInfo {
    let schema = if is_svg { &SVG_SCHEMA } else { &HTML_SCHEMA };
    if let Some(info) = schema.get(&name.to_lowercase()) {
        return info.clone();
    }
    let mut info = PropertyInfo {
        property: name.to_owned().into(),
        attribute: name.to_owned().into(),
        flags: "",
    };
    let is_word = |character: char| {
        character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':')
    };
    let data = name
        .split_at_checked(4)
        .filter(|(start, rest)| start.eq_ignore_ascii_case("data") && !rest.is_empty())
        .filter(|(_, rest)| rest.chars().all(is_word));
    if let Some((_, rest)) = data {
        let has_dash = rest
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0] == b'-' && pair[1].is_ascii_lowercase());
        if let Some(rest) = rest.strip_prefix('-') {
            info.property = data_property(rest).into();
        } else if !has_dash {
            info.attribute = data_attribute(rest).into();
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_attribute_by_either_name() {
        for (name, property, attribute) in [
            ("class", "className", "class"),
            ("className", "className", "class"),
            ("SRCSET", "srcSet", "srcset"),
            ("ariaLabel", "ariaLabel", "aria-label"),
            ("data-local-src", "dataLocalSrc", "data-local-src"),
            ("dataLocalSrc", "dataLocalSrc", "data-local-src"),
            ("data-1", "data1", "data-1"),
            ("data1", "data1", "data-1"),
            ("data-A-b", "dataAB", "data-A-b"),
            ("onfoo", "onfoo", "onfoo"),
        ] {
            let info = find_property(name, false);
            assert_eq!((&*info.property, &*info.attribute), (property, attribute));
        }
        assert_eq!(find_property("viewbox", false).property, "viewbox");
        assert_eq!(find_property("viewbox", true).property, "viewBox");
    }
}
