const fs = require("node:fs");
const path = require("node:path");
const { check } = require("./cef-cdp.cjs");

function packDocument(directory,file,parts) {
  const archiveScript = [
    "$ErrorActionPreference='Stop'",
    "Add-Type -AssemblyName System.IO.Compression.FileSystem",
    "$archive=[IO.Compression.ZipFile]::Open($env:NARU_OFFICE_FIXTURE_FILE,'Create')",
    "try { foreach ($part in (ConvertFrom-Json $env:NARU_FIXTURE_PARTS)) {",
    "  $source=Join-Path $env:NARU_OFFICE_FIXTURE_SOURCE $part",
    "  [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,$source,$part)",
    "} } finally { $archive.Dispose() }",
  ].join('\n');
  const packed=require('node:child_process').spawnSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',archiveScript],{windowsHide:true,encoding:'utf8',env:{...process.env,NARU_OFFICE_FIXTURE_SOURCE:directory,NARU_OFFICE_FIXTURE_FILE:file,NARU_FIXTURE_PARTS:JSON.stringify(parts)}});
  check(packed.status===0 && fs.existsSync(file),'Could not pack the synthetic Office document');
}

function packFixtureParts(filesDir,filename,parts) {
  const dir=path.join(filesDir,filename+'.parts');
  for(const [name,xml] of Object.entries(parts)){
    const dest=path.join(dir,name);
    fs.mkdirSync(path.dirname(dest),{recursive:true});
    fs.writeFileSync(dest,xml);
  }
  const file=path.join(filesDir,filename);
  packDocument(dir,file,Object.keys(parts));
  return file;
}

function buildPptxFixture(filesDir) {
  const rel='http://schemas.openxmlformats.org/officeDocument/2006/relationships';
  const pkg='http://schemas.openxmlformats.org/package/2006';
  const p='http://schemas.openxmlformats.org/presentationml/2006/main';
  const a='http://schemas.openxmlformats.org/drawingml/2006/main';
  const mainType='application/vnd.openxmlformats-officedocument.presentationml.';
  const slides=[
    {num:4,text:'가장 먼저 읽을 문장'},
    {num:2,text:'숨긴 자료 시험값',hidden:true},
    {num:1,text:'마지막 발표 문장'},
  ];
  function slide(row) {
    return '<p:sld xmlns:p="'+p+'" xmlns:a="'+a+'"'+(row.hidden?' show="0"':'')+'><p:cSld><p:spTree><p:sp><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>'+row.text+'</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>';
  }
  const parts={
    '[Content_Types].xml':'<Types xmlns="'+pkg+'/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/ppt/presentation.xml" ContentType="'+mainType+'presentation.main+xml"/>'+slides.map(s=>'<Override PartName="/ppt/slides/slide'+s.num+'.xml" ContentType="'+mainType+'slide+xml"/>').join('')+'</Types>',
    '_rels/.rels':'<Relationships xmlns="'+pkg+'/relationships"><Relationship Id="rId1" Type="'+rel+'/officeDocument" Target="ppt/presentation.xml"/></Relationships>',
    'ppt/presentation.xml':'<p:presentation xmlns:p="'+p+'" xmlns:r="'+rel+'"><p:sldIdLst>'+slides.map(s=>'<p:sldId id="'+(256+s.num)+'" r:id="rId'+s.num+'"/>').join('')+'</p:sldIdLst></p:presentation>',
    'ppt/_rels/presentation.xml.rels':'<Relationships xmlns="'+pkg+'/relationships">'+slides.map(s=>'<Relationship Id="rId'+s.num+'" Type="'+rel+'/slide" Target="slides/slide'+s.num+'.xml"/>').join('')+'</Relationships>',
    'ppt/notesSlides/notesSlide1.xml':'<p:notes xmlns:p="'+p+'" xmlns:a="'+a+'"><a:t>발표자 전용 시험값</a:t></p:notes>',
  };
  for(const s of slides) parts['ppt/slides/slide'+s.num+'.xml']=slide(s);
  const file=packFixtureParts(filesDir,'회의 발표.pptx',parts);
  return {file, visible:[slides[0].text,slides[2].text], hidden:[slides[1].text,'발표자 전용 시험값']};
}

function buildXlsxFixture(filesDir) {
  const ss='http://schemas.openxmlformats.org/spreadsheetml/2006/main';
  const rel='http://schemas.openxmlformats.org/officeDocument/2006/relationships';
  const pkg='http://schemas.openxmlformats.org/package/2006';
  const main='application/vnd.openxmlformats-officedocument.spreadsheetml.';
  const sheets=[
    {id:3,name:'첫째 장',rows:'<row r="1"><c r="A1" t="s"><v>0</v></c><c r="D1" t="str"><f>PRIVATE_FORMULA()</f><v>계산 결과</v></c><c r="E1" s="1"><v>40729</v></c><c r="F1"><v>40729</v></c></row><row r="2" hidden="1"><c r="A2" t="inlineStr"><is><t>숨긴 행 시험값</t></is></c></row>'},
    {id:2,name:'숨겨진 장',hidden:true,rows:'<row r="1"><c r="A1" t="inlineStr"><is><t>숨긴 시트 시험값</t></is></c></row>'},
    {id:1,name:'마지막 장',rows:'<row r="4"><c r="C4" t="inlineStr"><is><t>표의 마지막 문장</t></is></c></row>'},
  ];
  const parts={
    '[Content_Types].xml':'<Types xmlns="'+pkg+'/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/xl/workbook.xml" ContentType="'+main+'sheet.main+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="'+main+'sharedStrings+xml"/><Override PartName="/xl/styles.xml" ContentType="'+main+'styles+xml"/>'+sheets.map(s=>'<Override PartName="/xl/worksheets/sheet'+s.id+'.xml" ContentType="'+main+'worksheet+xml"/>').join('')+'</Types>',
    '_rels/.rels':'<Relationships xmlns="'+pkg+'/relationships"><Relationship Id="rId1" Type="'+rel+'/officeDocument" Target="xl/workbook.xml"/></Relationships>',
    'xl/workbook.xml':'<workbook xmlns="'+ss+'" xmlns:r="'+rel+'"><sheets>'+sheets.map(s=>'<sheet name="'+s.name+'" sheetId="'+s.id+'" r:id="rId'+s.id+'"'+(s.hidden?' state="veryHidden"':'')+'/>').join('')+'</sheets></workbook>',
    'xl/_rels/workbook.xml.rels':'<Relationships xmlns="'+pkg+'/relationships"><Relationship Id="strings" Type="'+rel+'/sharedStrings" Target="sharedStrings.xml"/><Relationship Id="style" Type="'+rel+'/styles" Target="styles.xml"/>'+sheets.map(s=>'<Relationship Id="rId'+s.id+'" Type="'+rel+'/worksheet" Target="worksheets/sheet'+s.id+'.xml"/>').join('')+'</Relationships>',
    'xl/styles.xml':'<styleSheet xmlns="'+ss+'"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/></cellXfs></styleSheet>',
    'xl/sharedStrings.xml':'<sst xmlns="'+ss+'" count="1" uniqueCount="1"><si><r><t>여행</t></r><r><t> 경비</t></r></si></sst>',
  };
  for(const s of sheets) parts['xl/worksheets/sheet'+s.id+'.xml']='<worksheet xmlns="'+ss+'"><sheetData>'+s.rows+'</sheetData></worksheet>';
  const file=packFixtureParts(filesDir,'회의 비용.xlsx',parts);
  return {file, visible:['여행 경비','계산 결과','E1: 2011-07-05','F1: 40729','표의 마지막 문장'], hidden:['숨긴 행 시험값','숨긴 시트 시험값','PRIVATE_FORMULA']};
}

module.exports = { packDocument, packFixtureParts, buildPptxFixture, buildXlsxFixture };
